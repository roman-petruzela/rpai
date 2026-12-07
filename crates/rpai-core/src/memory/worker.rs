//! Background queue for memory analysis.
//!
//! Jobs run one at a time, only after chat has been idle for a while and the
//! governor reports the `normal` power level. They are cancelled and
//! re-queued when a chat request arrives or the device needs to slow down,
//! so memory work never competes with the user or overloads the device.

use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::sync::mpsc;

use super::filter;
use crate::{
    graph::store::Knowledge,
    llm::LlmScheduler,
    modules::{Governor, PowerLevel},
};

const MAX_PREEMPTIONS: u32 = 5;

struct Job {
    message: String,
    preemptions: u32,
}

#[derive(Clone)]
pub struct MemoryQueue {
    sender: Option<mpsc::Sender<Job>>,
}

impl MemoryQueue {
    pub fn disabled() -> Self {
        Self { sender: None }
    }

    pub fn start(
        knowledge: Knowledge,
        scheduler: Arc<LlmScheduler>,
        governor: Governor,
        capacity: usize,
        idle_delay: Duration,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(capacity);
        tokio::spawn(run(receiver, knowledge, scheduler, governor, idle_delay));
        Self {
            sender: Some(sender),
        }
    }

    /// Queues analysis of a user message if it is worth analyzing.
    /// Returns a short, loggable description of what happened.
    pub fn schedule(&self, message: &str) -> &'static str {
        let Some(sender) = &self.sender else {
            return "disabled";
        };
        if let Err(reason) = filter::analysis_reason(message) {
            return reason;
        }
        let job = Job {
            message: message.to_string(),
            preemptions: 0,
        };
        match sender.try_send(job) {
            Ok(()) => "queued",
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!("memory queue is full; analysis for this message was skipped");
                "queue_full"
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::error!("memory worker is not running");
                "worker_stopped"
            }
        }
    }
}

async fn run(
    mut receiver: mpsc::Receiver<Job>,
    knowledge: Knowledge,
    scheduler: Arc<LlmScheduler>,
    governor: Governor,
    idle_delay: Duration,
) {
    let mut pending: VecDeque<Job> = VecDeque::new();
    let mut dirty = false;
    loop {
        if pending.is_empty() {
            if dirty {
                dirty = false;
                sleep_consolidate(&knowledge, &scheduler, &governor, idle_delay).await;
            }
            match receiver.recv().await {
                Some(job) => pending.push_back(job),
                None => return,
            }
        }
        while let Ok(job) = receiver.try_recv() {
            pending.push_back(job);
        }
        let Some(mut job) = pending.pop_front() else {
            continue;
        };

        loop {
            governor.wait_at_most(PowerLevel::Normal).await;
            scheduler.wait_for_idle(idle_delay).await;
            if governor.level() == PowerLevel::Normal {
                break;
            }
        }
        let permit = scheduler.acquire().await;
        let started = std::time::Instant::now();
        let outcome = tokio::select! {
            biased;
            _ = scheduler.interactive_started() => None,
            _ = governor.wait_above(PowerLevel::Normal) => None,
            result = knowledge.ingest(
                "chat",
                &job.message,
                None,
                filter::is_forget_request(&job.message),
            ) => Some(result),
        };
        drop(permit);

        match outcome {
            None if job.preemptions < MAX_PREEMPTIONS => {
                job.preemptions += 1;
                tracing::info!(
                    preemptions = job.preemptions,
                    "memory analysis preempted by chat or power level; re-queued"
                );
                pending.push_front(job);
            }
            None => tracing::warn!("memory analysis abandoned after repeated preemption"),
            Some(Ok(report)) => {
                dirty = true;
                tracing::info!(
                    entities_created = report.entities_created,
                    entities_matched = report.entities_matched,
                    observations = report.observations,
                    relations = report.relations,
                    forgotten = report.forgotten,
                    elapsed_s = started.elapsed().as_secs_f64(),
                    "memory analysis finished"
                );
            }
            Some(Err(error)) => tracing::warn!(
                %error,
                elapsed_s = started.elapsed().as_secs_f64(),
                "memory analysis failed"
            ),
        }
    }
}

/// Runs consolidation once the device is idle; abandoned (not retried) if
/// chat or the governor needs the machine.
async fn sleep_consolidate(
    knowledge: &Knowledge,
    scheduler: &Arc<LlmScheduler>,
    governor: &Governor,
    idle_delay: Duration,
) {
    governor.wait_at_most(PowerLevel::Normal).await;
    scheduler.wait_for_idle(idle_delay).await;
    let permit = scheduler.acquire().await;
    tokio::select! {
        biased;
        _ = scheduler.interactive_started() => {}
        _ = governor.wait_above(PowerLevel::Normal) => {}
        result = knowledge.consolidate() => {
            if let Err(error) = result {
                tracing::warn!(%error, "memory consolidation failed");
            }
        }
    }
    drop(permit);
}

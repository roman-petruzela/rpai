//! Background queue for memory analysis.
//!
//! Jobs run one at a time, only after chat has been idle for a while, and are
//! cancelled and re-queued when a chat request arrives, so memory work never
//! competes with the user for a CPU-bound model.

use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::sync::mpsc;

use super::{curator, filter};
use crate::{
    db::Db,
    llm::{LlmScheduler, OllamaClient},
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
        db: Db,
        llm: OllamaClient,
        scheduler: Arc<LlmScheduler>,
        capacity: usize,
        idle_delay: Duration,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(capacity);
        tokio::spawn(run(receiver, db, llm, scheduler, idle_delay));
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
    db: Db,
    llm: OllamaClient,
    scheduler: Arc<LlmScheduler>,
    idle_delay: Duration,
) {
    let mut pending: VecDeque<Job> = VecDeque::new();
    loop {
        if pending.is_empty() {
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

        scheduler.wait_for_idle(idle_delay).await;
        let permit = scheduler.acquire().await;
        let started = std::time::Instant::now();
        let outcome = tokio::select! {
            biased;
            _ = scheduler.interactive_started() => None,
            result = curator::analyze(&db, &llm, &job.message) => Some(result),
        };
        drop(permit);

        match outcome {
            None if job.preemptions < MAX_PREEMPTIONS => {
                job.preemptions += 1;
                tracing::info!(
                    preemptions = job.preemptions,
                    "memory analysis preempted by chat; re-queued"
                );
                pending.push_front(job);
            }
            None => tracing::warn!("memory analysis abandoned after repeated preemption"),
            Some(Ok(report)) => tracing::info!(
                created = report.created,
                updated = report.updated,
                unchanged = report.unchanged,
                rejected = report.rejected,
                forgotten = report.forgotten,
                elapsed_s = started.elapsed().as_secs_f64(),
                "memory analysis finished"
            ),
            Some(Err(error)) => tracing::warn!(
                %error,
                elapsed_s = started.elapsed().as_secs_f64(),
                "memory analysis failed"
            ),
        }
    }
}

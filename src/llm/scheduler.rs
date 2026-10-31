//! Coordinates access to Ollama between interactive chat and background work.
//!
//! * A semaphore bounds the number of concurrent generation requests.
//! * Interactive requests register themselves for their whole lifetime
//!   (context preparation included), so background jobs never start while a
//!   user is waiting.
//! * Background jobs wait for an idle period and are preempted as soon as an
//!   interactive request begins.

use std::{sync::Arc, time::Duration};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

pub struct LlmScheduler {
    permits: Arc<Semaphore>,
    interactive: watch::Sender<usize>,
}

/// Marks an interactive request as active until dropped.
pub struct InteractiveGuard {
    interactive: watch::Sender<usize>,
}

impl Drop for InteractiveGuard {
    fn drop(&mut self) {
        self.interactive
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

impl LlmScheduler {
    pub fn new(concurrency: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(concurrency.max(1))),
            interactive: watch::Sender::new(0),
        }
    }

    pub fn begin_interactive(&self) -> InteractiveGuard {
        self.interactive.send_modify(|count| *count += 1);
        InteractiveGuard {
            interactive: self.interactive.clone(),
        }
    }

    pub fn active_interactive(&self) -> usize {
        *self.interactive.borrow()
    }

    pub async fn acquire(&self) -> OwnedSemaphorePermit {
        self.permits
            .clone()
            .acquire_owned()
            .await
            .expect("scheduler semaphore is never closed")
    }

    /// Waits until no interactive request has been active for `delay`.
    pub async fn wait_for_idle(&self, delay: Duration) {
        let mut receiver = self.interactive.subscribe();
        loop {
            // The sender lives as long as `self`, so these cannot fail.
            let _ = receiver.wait_for(|count| *count == 0).await;
            tokio::select! {
                _ = tokio::time::sleep(delay) => return,
                _ = receiver.wait_for(|count| *count > 0) => continue,
            }
        }
    }

    /// Resolves when an interactive request is active.
    pub async fn interactive_started(&self) {
        let mut receiver = self.interactive.subscribe();
        let _ = receiver.wait_for(|count| *count > 0).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn background_waits_for_idle_and_is_preempted() {
        let scheduler = Arc::new(LlmScheduler::new(1));
        let guard = scheduler.begin_interactive();

        let waiter = {
            let scheduler = scheduler.clone();
            tokio::spawn(async move { scheduler.wait_for_idle(Duration::from_secs(5)).await })
        };
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert!(!waiter.is_finished());

        drop(guard);
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert!(waiter.is_finished());

        let preempt = {
            let scheduler = scheduler.clone();
            tokio::spawn(async move { scheduler.interactive_started().await })
        };
        tokio::task::yield_now().await;
        assert!(!preempt.is_finished());
        let _guard = scheduler.begin_interactive();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(preempt.is_finished());
    }
}

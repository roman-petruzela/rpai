//! The event bus: the backbone connecting the core to every client.
//!
//! Events get a monotonic sequence number. The bus also keeps the small amount
//! of live state (assistant state, metrics) needed to build a [`Snapshot`], so
//! late or lagging subscribers can resynchronise.

use std::sync::{Arc, Mutex, MutexGuard};

use rpai_proto::{AssistantState, Envelope, Event, Metrics};
use tokio::sync::broadcast;

const CAPACITY: usize = 512;

#[derive(Default)]
struct Live {
    seq: u64,
    state: AssistantState,
    metrics: Metrics,
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<Envelope>,
    live: Arc<Mutex<Live>>,
}

/// State captured together with a subscription, without a gap between the two.
#[derive(Clone, Copy, Debug)]
pub struct LiveState {
    pub seq: u64,
    pub state: AssistantState,
    pub metrics: Metrics,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(CAPACITY);
        Self {
            tx,
            live: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Live> {
        // The guarded data stays valid even if a holder panicked.
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Publishes an event and returns its sequence number.
    pub fn emit(&self, event: Event) -> u64 {
        let mut live = self.lock();
        live.seq += 1;
        match &event {
            Event::StateChanged { state } => live.state = *state,
            Event::Metrics(metrics) => live.metrics = *metrics,
            _ => {}
        }
        let seq = live.seq;
        // No receivers is normal (no client connected).
        let _ = self.tx.send(Envelope { seq, event });
        seq
    }

    /// Subscribes and returns the state at that instant. Events emitted after
    /// this call are delivered to the receiver; none are missed in between.
    pub fn subscribe(&self) -> (LiveState, broadcast::Receiver<Envelope>) {
        let live = self.lock();
        let receiver = self.tx.subscribe();
        let state = LiveState {
            seq: live.seq,
            state: live.state,
            metrics: live.metrics,
        };
        (state, receiver)
    }

    pub fn live(&self) -> LiveState {
        let live = self.lock();
        LiveState {
            seq: live.seq,
            state: live.state,
            metrics: live.metrics,
        }
    }

    pub fn log(&self, channel: &str, text: impl Into<String>) {
        self.emit(Event::Log {
            channel: channel.to_string(),
            text: text.into(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sequence_is_monotonic_and_state_tracked() {
        let bus = EventBus::new();
        let (start, mut rx) = bus.subscribe();
        assert_eq!(start.seq, 0);
        bus.emit(Event::StateChanged {
            state: AssistantState::Thinking,
        });
        bus.emit(Event::Token {
            text: "a".into(),
            stream: String::new(),
        });
        assert_eq!(rx.recv().await.map(|e| e.seq), Ok(1));
        assert_eq!(rx.recv().await.map(|e| e.seq), Ok(2));
        assert_eq!(bus.live().state, AssistantState::Thinking);
        assert_eq!(bus.live().seq, 2);
    }

    #[tokio::test]
    async fn slow_receiver_sees_lag() {
        let bus = EventBus::new();
        let (_, mut rx) = bus.subscribe();
        for _ in 0..(CAPACITY + 10) {
            bus.emit(Event::Token {
                text: "x".into(),
                stream: String::new(),
            });
        }
        assert!(matches!(
            rx.recv().await,
            Err(broadcast::error::RecvError::Lagged(_))
        ));
    }

    #[test]
    fn emit_without_subscribers_is_fine() {
        let bus = EventBus::new();
        assert_eq!(
            bus.emit(Event::Token {
                text: "x".into(),
                stream: String::new()
            }),
            1
        );
    }
}

//! Sequence-numbered event stream with a replay buffer.
//!
//! Every event gets the next number of the current *epoch* (one daemon run).
//! The last [`REPLAY`] events are kept so a client that lost its connection
//! can continue from the last number it saw. A client whose resume point is
//! gone (other epoch, buffer overrun) is told to re-list instead.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use ndm_proto::{Event, EventEnvelope};
use ndm_store::now_ms;
use tokio::sync::broadcast;

/// Events kept for resume.
const REPLAY: usize = 8192;
/// Live subscribers that fall this far behind are told to resync.
const LIVE_BUFFER: usize = 2048;

struct State {
    seq: u64,
    ring: VecDeque<Arc<EventEnvelope>>,
}

/// Publishes events and serves replay + live subscriptions.
#[derive(Clone)]
pub struct EventBus {
    epoch: Arc<str>,
    state: Arc<Mutex<State>>,
    tx: broadcast::Sender<Arc<EventEnvelope>>,
}

/// A subscription: replay first, then the live receiver.
pub struct Subscription {
    /// Events after the requested resume point, oldest first.
    pub backlog: Vec<Arc<EventEnvelope>>,
    /// Live events; skip anything with `seq <=` the last backlog entry.
    pub live: broadcast::Receiver<Arc<EventEnvelope>>,
    /// Set when the resume point cannot be honoured; the client must re-list.
    pub resync: Option<String>,
    /// Last sequence number issued when subscribing.
    pub seq: u64,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    /// A bus with a fresh random epoch.
    pub fn new() -> Self {
        let mut raw = [0u8; 6];
        // A failing OS RNG is not worth dying for here: the epoch only needs
        // to differ between daemon runs, so fall back to the clock.
        if getrandom::fill(&mut raw).is_err() {
            raw.copy_from_slice(&now_ms().to_le_bytes()[..6]);
        }
        let (tx, _) = broadcast::channel(LIVE_BUFFER);
        Self {
            epoch: hex::encode(raw).into(),
            state: Arc::new(Mutex::new(State {
                seq: 0,
                ring: VecDeque::new(),
            })),
            tx,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The id of this daemon run.
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// The last sequence number issued (0 before the first event).
    pub fn seq(&self) -> u64 {
        self.lock().seq
    }

    /// Publish an event; returns its sequence number.
    pub fn publish(&self, event: Event) -> u64 {
        let mut st = self.lock();
        st.seq += 1;
        let env = Arc::new(EventEnvelope {
            epoch: self.epoch.to_string(),
            seq: st.seq,
            at_ms: now_ms(),
            event,
        });
        if st.ring.len() == REPLAY {
            st.ring.pop_front();
        }
        st.ring.push_back(Arc::clone(&env));
        // Sent under the lock so live order equals sequence order. No
        // receivers is fine.
        let _ = self.tx.send(env);
        st.seq
    }

    /// Subscribe, resuming after `last` (`(epoch, seq)` parsed from `Last-Event-ID`).
    /// Replay snapshot and live subscription are taken under one lock, so no
    /// event is lost or duplicated between them.
    pub fn subscribe(&self, last: Option<(String, u64)>) -> Subscription {
        let st = self.lock();
        let live = self.tx.subscribe();
        let mut sub = Subscription {
            backlog: Vec::new(),
            live,
            resync: None,
            seq: st.seq,
        };
        let Some((epoch, after)) = last else {
            return sub;
        };
        if *epoch != *self.epoch {
            sub.resync = Some("the daemon restarted since this client last connected".into());
        } else if after > st.seq {
            sub.resync = Some("unknown sequence number".into());
        } else if after < st.seq && st.ring.front().is_none_or(|f| f.seq > after + 1) {
            sub.resync = Some("the requested events are no longer buffered".into());
        } else {
            sub.backlog = st.ring.iter().filter(|e| e.seq > after).cloned().collect();
        }
        sub
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndm_types::JobId;

    fn ev() -> Event {
        Event::JobRemoved { id: JobId::new() }
    }

    #[test]
    fn numbers_increase_and_replay_resumes() {
        let bus = EventBus::new();
        for _ in 0..5 {
            bus.publish(ev());
        }
        assert_eq!(bus.seq(), 5);
        let epoch = bus.epoch().to_owned();
        let sub = bus.subscribe(Some((epoch.clone(), 3)));
        assert_eq!(
            sub.backlog.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [4, 5]
        );
        assert!(sub.resync.is_none());
        // Caught up: nothing to replay, no resync.
        let sub = bus.subscribe(Some((epoch.clone(), 5)));
        assert!(sub.backlog.is_empty() && sub.resync.is_none());
        // Foreign epoch or a number from the future: resync.
        assert!(bus.subscribe(Some(("other".into(), 1))).resync.is_some());
        assert!(bus.subscribe(Some((epoch, 99))).resync.is_some());
    }

    #[test]
    fn overrun_buffer_asks_for_resync() {
        let bus = EventBus::new();
        for _ in 0..(REPLAY + 10) {
            bus.publish(ev());
        }
        let epoch = bus.epoch().to_owned();
        assert!(bus.subscribe(Some((epoch.clone(), 1))).resync.is_some());
        let edge = bus.seq() - u64::try_from(REPLAY).expect("fits");
        let sub = bus.subscribe(Some((epoch, edge)));
        assert!(sub.resync.is_none());
        assert_eq!(sub.backlog.len(), REPLAY);
    }
}

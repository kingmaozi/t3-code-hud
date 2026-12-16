//! Bounded, process-local SSE replay. Subscribers never hold the ring lock during I/O.
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

const CAPACITY: usize = 256;

#[derive(Clone, Debug, PartialEq)]
pub struct BusEvent {
    pub id: u64,
    pub event: String,
    pub data: Value,
}

#[derive(Debug, PartialEq)]
pub enum WaitResult {
    Events(Vec<BusEvent>),
    Resync { latest_id: u64 },
    Heartbeat,
    Shutdown,
}

#[derive(Default)]
struct RingState {
    latest: u64,
    events: VecDeque<BusEvent>,
}

#[derive(Default)]
pub struct EventBus {
    ring: Mutex<RingState>,
    changed: Condvar,
}

impl EventBus {
    pub fn latest_id(&self) -> u64 {
        self.ring.lock().unwrap_or_else(|e| e.into_inner()).latest
    }

    pub fn publish(&self, event: &str, data: Value) -> u64 {
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let id = ring.latest + 1;
        if ring.events.len() == CAPACITY {
            ring.events.pop_front();
        }
        ring.events.push_back(BusEvent {
            id,
            event: event.to_owned(),
            data,
        });
        ring.latest = id;
        drop(ring);
        self.changed.notify_all();
        id
    }

    pub fn wait_after(&self, last_id: u64, shutdown: &AtomicBool, timeout: Duration) -> WaitResult {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let (ring, _) = self
            .changed
            .wait_timeout_while(ring, timeout, |r| {
                !shutdown.load(Ordering::Acquire) && last_id == r.latest
            })
            .unwrap_or_else(|e| e.into_inner());
        if shutdown.load(Ordering::Acquire) {
            return WaitResult::Shutdown;
        }
        // A future cursor can belong to a previous daemon process.
        let Some(count) = ring
            .latest
            .checked_sub(last_id)
            .filter(|n| *n <= ring.events.len() as u64)
        else {
            return WaitResult::Resync {
                latest_id: ring.latest,
            };
        };
        if count == 0 {
            return WaitResult::Heartbeat;
        }
        WaitResult::Events(
            ring.events
                .range(ring.events.len() - count as usize..)
                .cloned()
                .collect(),
        )
    }

    pub(crate) fn wait_for_shutdown(&self, shutdown: &AtomicBool, interval: Duration) -> bool {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        drop(
            self.changed
                .wait_timeout_while(ring, interval, |_| !shutdown.load(Ordering::Acquire)),
        );
        shutdown.load(Ordering::Acquire)
    }

    /// Call after setting the shared flag. Synchronize with the predicate check
    /// so a waiter cannot miss notification between checking and sleeping.
    pub fn notify_shutdown(&self) {
        drop(self.ring.lock().unwrap_or_else(|e| e.into_inner()));
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    #[test]
    fn wakes_for_publish_and_shutdown() {
        let bus = EventBus::default();
        let stop = AtomicBool::new(false);
        thread::scope(|s| {
            let reader = s.spawn(|| bus.wait_after(0, &stop, Duration::from_secs(3)));
            thread::sleep(Duration::from_millis(15));
            let start = std::time::Instant::now();
            bus.publish("plan:changed", Value::Null);
            assert!(matches!(reader.join(), Ok(WaitResult::Events(v)) if v.len()==1 && v[0].id==1));
            assert!(start.elapsed() < Duration::from_millis(200));
            let reader = s.spawn(|| bus.wait_after(1, &stop, Duration::from_secs(3)));
            thread::sleep(Duration::from_millis(15));
            let start = std::time::Instant::now();
            stop.store(true, Ordering::Release);
            bus.notify_shutdown();
            assert!(matches!(reader.join(), Ok(WaitResult::Shutdown)));
            assert!(start.elapsed() < Duration::from_millis(200));
        });
    }

    #[test]
    fn replay_cursor_boundary_and_heartbeat() {
        let bus = EventBus::default();
        let stop = AtomicBool::new(false);
        for _ in 0..257 {
            bus.publish("test", Value::Null);
        }
        let read = |id| bus.wait_after(id, &stop, Duration::ZERO);
        assert_eq!(read(0), WaitResult::Resync { latest_id: 257 });
        assert!(
            matches!(read(1), WaitResult::Events(v) if v.len()==256 && v[0].id==2 && v[255].id==257)
        );
        assert_eq!(read(257), WaitResult::Heartbeat);
        assert_eq!(read(u64::MAX), WaitResult::Resync { latest_id: 257 });
    }
}

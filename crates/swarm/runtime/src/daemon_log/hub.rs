//! In-memory ring buffer and broadcast hub powering the `LogStream` Cap'n Proto RPC interface.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use egregore_contracts::LogRecord;
use tokio::sync::broadcast;

/// Default number of recent log records retained in memory for reconnecting subscribers.
pub const DEFAULT_LOG_HISTORY: usize = 2048;

#[derive(Debug)]
struct Inner {
    next_seq: u64,
    capacity: usize,
    ring: VecDeque<LogRecord>,
}

/// Thread-safe log fan-out assigning monotonic sequence numbers and retaining recent records.
#[derive(Debug, Clone)]
pub struct LogHub {
    inner: Arc<Mutex<Inner>>,
    tx: broadcast::Sender<LogRecord>,
}

impl Default for LogHub {
    fn default() -> Self {
        Self::new(DEFAULT_LOG_HISTORY)
    }
}

impl LogHub {
    /// Creates a new log hub retaining up to `capacity` recent records.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        let (tx, _rx) = broadcast::channel(cap);
        Self { inner: Arc::new(Mutex::new(Inner { next_seq: 1, capacity: cap, ring: VecDeque::new() })), tx }
    }

    /// Assigns the next monotonic sequence number, stores `record` in the ring buffer, and broadcasts it.
    pub fn publish(&self, mut record: LogRecord) -> LogRecord {
        if let Ok(mut guard) = self.inner.lock() {
            record.seq = guard.next_seq;
            guard.next_seq = guard.next_seq.saturating_add(1);
            if guard.ring.len() >= guard.capacity {
                guard.ring.pop_front();
            }
            guard.ring.push_back(record.clone());
        }
        drop(self.tx.send(record.clone()));
        record
    }

    /// Returns up to `limit` records strictly after `after_seq`, oldest first.
    #[must_use]
    pub fn recent_after(&self, after_seq: u64, limit: usize) -> Vec<LogRecord> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        guard.ring.iter().filter(|rec| rec.seq > after_seq).take(limit).cloned().collect()
    }

    /// Returns the sequence number of the latest record, or 0 before the first.
    #[must_use]
    pub fn last_seq(&self) -> u64 {
        self.inner.lock().ok().and_then(|guard| guard.ring.back().map(|rec| rec.seq)).unwrap_or(0)
    }

    /// Subscribes to newly published log records.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<LogRecord> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::{LogBlock, LogRecord, LogTone};

    use super::LogHub;

    fn sample(text: &str) -> LogRecord {
        LogRecord {
            seq: 0,
            timestamp: "2026-12-19T01:00:00-06:00".to_owned(),
            verb: "pass".to_owned(),
            text: text.to_owned(),
            sentences: vec![text.to_owned()],
            tone: LogTone::Quiet,
            block: LogBlock::None,
            next_pass: None,
        }
    }

    #[test]
    fn publishes_sequential_records_and_evicts_oldest_past_capacity() {
        // Setup
        let hub = LogHub::new(2);
        let mut rx = hub.subscribe();

        // Execute
        let r1 = hub.publish(sample("one"));
        let r2 = hub.publish(sample("two"));
        let first_live = rx.try_recv().expect("r1");
        let r3 = hub.publish(sample("three"));

        // Assert
        assert_eq!((r1.seq, r2.seq, r3.seq), (1, 2, 3));
        assert_eq!(hub.recent_after(0, 10).iter().map(|r| r.seq).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(hub.recent_after(2, 10).iter().map(|r| r.seq).collect::<Vec<_>>(), [3]);
        assert_eq!(first_live.seq, 1);
    }

    #[test]
    fn the_last_sequence_number_follows_each_publish() {
        // Setup
        let hub = LogHub::new(4);
        let before = hub.last_seq();

        // Execute
        hub.publish(sample("one"));
        let second = hub.publish(sample("two"));

        // Assert
        assert_eq!((before, hub.last_seq()), (0, second.seq));
    }
}

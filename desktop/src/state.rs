//! Clips in flight between the network threads and the clipboard loop.

use crate::proto::MAX_BYTES;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const MAX_PENDING: usize = 16;
const MAX_PENDING_BYTES: usize = 2 * MAX_BYTES;

#[derive(Clone)]
pub struct Clip {
    pub kind: String, // "text" | "image" | "file"
    pub mime: String,
    pub name: String,
    pub hash: String,
    pub data: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum Accepted {
    Queued,
    Duplicate,
    Busy,
}

#[derive(Default)]
struct Inner {
    seq: u64,
    latest: Option<Arc<Clip>>,
    last_inbound: Option<(String, Instant)>,
    pending: VecDeque<Clip>,
}

#[derive(Default)]
pub struct SyncState {
    pub paused: AtomicBool,
    inner: Mutex<Inner>,
    outbound: Condvar,
}

impl SyncState {
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Offers a local clip to the phones, unless it is the echo of what one just sent.
    pub fn publish(&self, clip: Clip) {
        let mut st = self.inner.lock().unwrap();
        if let Some((hash, at)) = &st.last_inbound
            && *hash == clip.hash
            && at.elapsed() < Duration::from_secs(4)
        {
            return;
        }
        st.seq += 1;
        eprintln!(
            "[ClipSync] Queued outbound #{} {} '{}' ({} bytes)",
            st.seq,
            clip.kind,
            clip.name,
            clip.data.len()
        );
        st.latest = Some(Arc::new(clip));
        self.outbound.notify_all();
    }

    pub fn seq(&self) -> u64 {
        self.inner.lock().unwrap().seq
    }

    pub fn wait_outbound(&self, since: u64, timeout: Duration) -> Option<(u64, Arc<Clip>)> {
        let st = self.inner.lock().unwrap();
        let (st, _) = self
            .outbound
            .wait_timeout_while(st, timeout, |s| s.seq <= since)
            .unwrap();
        if st.seq <= since {
            return None;
        }
        st.latest.clone().map(|c| (st.seq, c))
    }

    pub fn enqueue_inbound(&self, clip: Clip) -> Accepted {
        if self.is_paused() {
            return Accepted::Busy;
        }
        let mut st = self.inner.lock().unwrap();
        if let Some((hash, at)) = &st.last_inbound
            && *hash == clip.hash
            && at.elapsed() < Duration::from_secs(2)
        {
            return Accepted::Duplicate;
        }
        let bytes: usize = st.pending.iter().map(|c| c.data.len()).sum();
        if st.pending.len() >= MAX_PENDING || bytes + clip.data.len() > MAX_PENDING_BYTES {
            return Accepted::Busy;
        }
        st.last_inbound = Some((clip.hash.clone(), Instant::now()));
        st.pending.push_back(clip);
        Accepted::Queued
    }

    pub fn take_inbound(&self) -> Option<Clip> {
        self.inner.lock().unwrap().pending.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(s: &str) -> Clip {
        Clip {
            kind: "text".into(),
            mime: "text/plain".into(),
            name: "clip.txt".into(),
            hash: s.into(),
            data: s.into(),
        }
    }

    #[test]
    fn outbound_waits_and_suppresses_echo() {
        let s = SyncState::default();
        assert!(s.wait_outbound(0, Duration::from_millis(10)).is_none());
        s.publish(clip("a"));
        assert_eq!(s.wait_outbound(0, Duration::ZERO).unwrap().0, 1);
        assert!(s.wait_outbound(1, Duration::ZERO).is_none());
        assert_eq!(s.enqueue_inbound(clip("b")), Accepted::Queued);
        s.publish(clip("b"));
        assert_eq!(s.seq(), 1);
    }

    #[test]
    fn inbound_keeps_every_clip_in_order() {
        let s = SyncState::default();
        assert_eq!(s.enqueue_inbound(clip("a")), Accepted::Queued);
        assert_eq!(s.enqueue_inbound(clip("a")), Accepted::Duplicate);
        assert_eq!(s.enqueue_inbound(clip("b")), Accepted::Queued);
        assert_eq!(s.take_inbound().unwrap().hash, "a");
        assert_eq!(s.take_inbound().unwrap().hash, "b");
        assert!(s.take_inbound().is_none());
        s.paused.store(true, Ordering::Relaxed);
        assert_eq!(s.enqueue_inbound(clip("c")), Accepted::Busy);
    }
}

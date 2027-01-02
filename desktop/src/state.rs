//! Clips in flight between the network threads and the clipboard loop.

use crate::journal::{Journal, say};
use crate::proto::MAX_BYTES;
use std::collections::VecDeque;
use std::net::IpAddr;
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
    /// Marked as secret by the app that copied it.
    pub secret: bool,
}

/// The latest local clip, as handed to a device.
pub struct Outbound {
    pub seq: u64,
    pub clip: Arc<Clip>,
    pub age: Duration,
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
    latest: Option<(Arc<Clip>, Instant)>,
    last_inbound: Option<(String, Instant)>,
    pending: VecDeque<Arc<Clip>>,
}

#[derive(Default)]
pub struct SyncState {
    pub paused: AtomicBool,
    pub journal: Journal,
    inner: Mutex<Inner>,
    outbound: Condvar,
}

impl SyncState {
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Offers a local clip to the other devices, unless it is the echo of what one just sent.
    pub fn publish(&self, clip: Arc<Clip>) {
        let mut st = self.inner.lock().unwrap();
        if let Some((hash, at)) = &st.last_inbound
            && *hash == clip.hash
            && at.elapsed() < Duration::from_secs(4)
        {
            return;
        }
        st.seq += 1;
        say!(
            "Queued outbound #{} {} '{}' ({} bytes)",
            st.seq,
            clip.kind,
            clip.name,
            clip.data.len()
        );
        self.journal.add(&clip, None);
        st.latest = Some((clip, Instant::now()));
        self.outbound.notify_all();
    }

    pub fn seq(&self) -> u64 {
        self.inner.lock().unwrap().seq
    }

    pub fn wait_outbound(&self, since: u64, timeout: Duration) -> Option<Outbound> {
        let st = self.inner.lock().unwrap();
        let (st, _) = self
            .outbound
            .wait_timeout_while(st, timeout, |s| s.seq <= since)
            .unwrap();
        if st.seq <= since {
            return None;
        }
        st.latest.as_ref().map(|(clip, at)| Outbound {
            seq: st.seq,
            clip: Arc::clone(clip),
            age: at.elapsed(),
        })
    }

    pub fn enqueue_inbound(&self, clip: Arc<Clip>, from: IpAddr) -> Accepted {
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
        say!("Received {} '{}' ({} bytes) from {from}", clip.kind, clip.name, clip.data.len());
        self.journal.add(&clip, Some(from));
        st.pending.push_back(clip);
        Accepted::Queued
    }

    pub fn take_inbound(&self) -> Option<Arc<Clip>> {
        self.inner.lock().unwrap().pending.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    fn clip(s: &str) -> Arc<Clip> {
        Arc::new(Clip {
            kind: "text".into(),
            mime: "text/plain".into(),
            name: "clip.txt".into(),
            hash: s.into(),
            data: s.into(),
            secret: false,
        })
    }

    #[test]
    fn outbound_waits_and_suppresses_echo() {
        let s = SyncState::default();
        assert!(s.wait_outbound(0, Duration::from_millis(10)).is_none());
        s.publish(clip("a"));
        assert_eq!(s.wait_outbound(0, Duration::ZERO).unwrap().seq, 1);
        assert!(s.wait_outbound(1, Duration::ZERO).is_none());
        assert_eq!(s.enqueue_inbound(clip("b"), PHONE), Accepted::Queued);
        s.publish(clip("b"));
        assert_eq!(s.seq(), 1);
    }

    #[test]
    fn inbound_keeps_every_clip_in_order() {
        let s = SyncState::default();
        assert_eq!(s.enqueue_inbound(clip("a"), PHONE), Accepted::Queued);
        assert_eq!(s.enqueue_inbound(clip("a"), PHONE), Accepted::Duplicate);
        assert_eq!(s.enqueue_inbound(clip("b"), PHONE), Accepted::Queued);
        assert_eq!(s.take_inbound().unwrap().hash, "a");
        assert_eq!(s.take_inbound().unwrap().hash, "b");
        assert!(s.take_inbound().is_none());
        s.paused.store(true, Ordering::Relaxed);
        assert_eq!(s.enqueue_inbound(clip("c"), PHONE), Accepted::Busy);
    }
}

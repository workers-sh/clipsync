//! What the window shows: log lines, clip history and the devices we have met.
//! Kept in memory only.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use crate::state::Clip;
use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const MAX_LINES: usize = 500;
const MAX_ENTRIES: usize = 100;
const MAX_ENTRY_BYTES: usize = 64 * 1024 * 1024;

// MARK: - Log

static LINES: Mutex<VecDeque<(SystemTime, String)>> = Mutex::new(VecDeque::new());
static REVISION: AtomicU64 = AtomicU64::new(0);

/// Writes a line to stderr and to the log that the window shows.
macro_rules! say {
    ($($arg:tt)*) => { $crate::journal::log(format!($($arg)*)) };
}
pub(crate) use say;

pub fn log(line: String) {
    // Unlike eprintln!, does not panic when there is nowhere to write.
    let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("[ClipSync] {line}\n").as_bytes());
    let mut lines = LINES.lock().unwrap();
    if lines.len() >= MAX_LINES {
        lines.pop_front();
    }
    lines.push_back((SystemTime::now(), line));
    drop(lines);
    touch();
}

/// The newest `n` lines, newest first.
pub fn lines(n: usize) -> Vec<(SystemTime, String)> {
    LINES.lock().unwrap().iter().rev().take(n).cloned().collect()
}

pub fn clear_lines() {
    LINES.lock().unwrap().clear();
    touch();
}

/// Changes whenever there is something new to show.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

pub fn touch() {
    REVISION.fetch_add(1, Ordering::Relaxed);
}

// MARK: - Clips and devices

#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub at: SystemTime,
    pub clip: Arc<Clip>,
    /// The device it came from; `None` for our own clips.
    pub from: Option<IpAddr>,
    /// Where a received file was saved.
    pub path: Option<PathBuf>,
    /// How many devices have taken it.
    pub delivered: u32,
}

#[derive(Clone)]
pub struct Device {
    pub name: String,
    pub computer: bool,
    pub last_seen: SystemTime,
    /// Clips it gave us, and clips it took from us.
    pub gave: u32,
    pub took: u32,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Totals {
    pub sent: u32,
    pub sent_bytes: u64,
    pub received: u32,
    pub received_bytes: u64,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    entries: VecDeque<Entry>,
    devices: BTreeMap<IpAddr, Device>,
    totals: Totals,
}

#[derive(Default)]
pub struct Journal {
    /// Off without a window, so that clips are not kept in memory for nobody.
    pub keep_clips: AtomicBool,
    inner: Mutex<Inner>,
}

impl Journal {
    /// Notes an authenticated message from a device. Its greeting says who it is.
    pub fn seen(&self, ip: IpAddr, greeting: Option<(&str, bool)>) {
        let mut st = self.inner.lock().unwrap();
        let device = st.device(ip);
        device.last_seen = SystemTime::now();
        if let Some((name, computer)) = greeting {
            device.name = name.chars().filter(|c| !c.is_control()).take(40).collect();
            device.computer = computer;
        }
        drop(st);
        touch();
    }

    pub fn add(&self, clip: &Arc<Clip>, from: Option<IpAddr>) {
        let mut st = self.inner.lock().unwrap();
        if let Some(ip) = from {
            st.totals.received += 1;
            st.totals.received_bytes += clip.data.len() as u64;
            st.device(ip).gave += 1;
        }
        if self.keep_clips.load(Ordering::Relaxed) {
            let id = st.next_id;
            st.next_id += 1;
            st.entries.push_front(Entry {
                id,
                at: SystemTime::now(),
                clip: Arc::clone(clip),
                from,
                path: None,
                delivered: 0,
            });
            let mut bytes: usize = st.entries.iter().map(|e| e.clip.data.len()).sum();
            while st.entries.len() > MAX_ENTRIES || bytes > MAX_ENTRY_BYTES {
                bytes -= st.entries.pop_back().map_or(0, |e| e.clip.data.len());
            }
        }
        drop(st);
        touch();
    }

    pub fn delivered(&self, clip: &Arc<Clip>, to: IpAddr) {
        let mut st = self.inner.lock().unwrap();
        st.totals.sent += 1;
        st.totals.sent_bytes += clip.data.len() as u64;
        st.device(to).took += 1;
        // A clip sent again has several entries; the newest one is meant.
        if let Some(e) = st.entries.iter_mut().find(|e| e.from.is_none() && Arc::ptr_eq(&e.clip, clip)) {
            e.delivered += 1;
        }
        drop(st);
        touch();
    }

    pub fn saved(&self, clip: &Arc<Clip>, path: PathBuf) {
        let mut st = self.inner.lock().unwrap();
        if let Some(e) = st.entries.iter_mut().find(|e| Arc::ptr_eq(&e.clip, clip)) {
            e.path = Some(path);
        }
        drop(st);
        touch();
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.inner.lock().unwrap().entries.iter().cloned().collect()
    }

    pub fn devices(&self) -> Vec<(IpAddr, Device)> {
        self.inner.lock().unwrap().devices.iter().map(|(ip, p)| (*ip, p.clone())).collect()
    }

    pub fn totals(&self) -> Totals {
        self.inner.lock().unwrap().totals
    }

    pub fn clear_entries(&self) {
        self.inner.lock().unwrap().entries.clear();
        touch();
    }

    /// After a token change nobody is paired any more.
    pub fn forget_devices(&self) {
        self.inner.lock().unwrap().devices.clear();
        touch();
    }
}

impl Inner {
    fn device(&mut self, ip: IpAddr) -> &mut Device {
        self.devices.entry(ip).or_insert_with(|| Device {
            name: String::new(),
            computer: false,
            last_seen: SystemTime::now(),
            gave: 0,
            took: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(len: usize) -> Arc<Clip> {
        Arc::new(Clip {
            kind: "text".into(),
            mime: "text/plain".into(),
            name: "clip.txt".into(),
            hash: String::new(),
            data: vec![b'x'; len],
            secret: false,
        })
    }

    #[test]
    fn history_is_bounded_and_counts_deliveries() {
        let ip: IpAddr = "10.0.0.2".parse().unwrap();
        let j = Journal::default();
        j.add(&clip(5), Some(ip));
        assert!(j.entries().is_empty(), "nothing is kept without a window");
        j.keep_clips.store(true, Ordering::Relaxed);
        let mine = clip(7);
        j.add(&mine, None);
        j.delivered(&mine, ip);
        assert_eq!(j.entries()[0].delivered, 1);
        let t = Totals { sent: 1, sent_bytes: 7, received: 1, received_bytes: 5 };
        assert_eq!(j.totals(), t);
        for _ in 0..MAX_ENTRIES + 5 {
            j.add(&clip(1), None);
        }
        assert_eq!(j.entries().len(), MAX_ENTRIES);
        for _ in 0..3 {
            j.add(&clip(MAX_ENTRY_BYTES / 2), None);
        }
        assert_eq!(j.entries().len(), 2);
    }

    #[test]
    fn device_keeps_its_name() {
        let ip: IpAddr = "10.0.0.2".parse().unwrap();
        let j = Journal::default();
        j.seen(ip, Some(("Pixel\n8", false)));
        j.seen(ip, None);
        assert_eq!(j.devices()[0].1.name, "Pixel8");
        j.forget_devices();
        assert!(j.devices().is_empty());
    }
}

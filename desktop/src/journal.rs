//! What the window shows: log lines, clip history and the devices we have met.
//! The history also goes to disk, see `history`; the rest is kept in memory only.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use crate::history::Store;
use crate::state::Clip;
use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LINES: usize = 500;
/// The history has no age limit; these only keep it from filling the disk.
const MAX_ENTRIES: usize = 10_000;
/// Passwords are kept in memory, so only a few.
const MAX_SECRETS: usize = 20;
const MAX_ENTRY_BYTES: u64 = 2 * 1024 * 1024 * 1024;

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
    /// Grows with time, across restarts too.
    pub id: u64,
    pub at: SystemTime,
    pub kind: String,
    pub mime: String,
    pub name: String,
    pub size: u64,
    /// The beginning of a text.
    pub preview: String,
    /// The device it came from; `None` for our own clips.
    pub from: Option<String>,
    /// Where a received file was saved.
    pub path: Option<PathBuf>,
    /// How many devices have taken it.
    pub delivered: u32,
    /// The clip itself, while someone still uses it.
    pub live: Weak<Clip>,
    /// Passwords stay in memory and never reach the disk.
    pub secret: Option<Arc<Clip>>,
}

impl Entry {
    fn is(&self, clip: &Arc<Clip>) -> bool {
        std::ptr::eq(self.live.as_ptr(), Arc::as_ptr(clip))
    }
}

fn preview(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(&text[..text.len().min(600)]);
    let words: Vec<_> = text.split_whitespace().collect();
    words.join(" ").chars().take(120).collect()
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
    last_id: u64,
    /// `None` without a window: then nobody would see the history.
    store: Option<Arc<Store>>,
    entries: VecDeque<Entry>,
    devices: BTreeMap<IpAddr, Device>,
    totals: Totals,
}

#[derive(Default)]
pub struct Journal {
    inner: Arc<Mutex<Inner>>,
}

impl Journal {
    /// Starts keeping clips in this folder. Earlier ones appear a moment later.
    pub fn open_history(&self, dir: PathBuf) {
        let (found, cleared) = (Arc::clone(&self.inner), Arc::clone(&self.inner));
        let store = Store::open(
            dir,
            move |old| {
                let mut st = found.lock().unwrap();
                st.last_id = st.last_id.max(old.first().map_or(0, |e| e.id));
                st.entries.extend(old);
                drop(st);
                touch();
            },
            move |up_to| {
                cleared.lock().unwrap().entries.retain(|e| e.id > up_to);
                touch();
            },
        );
        self.inner.lock().unwrap().store = Some(Arc::new(store));
    }

    fn store(&self) -> Option<Arc<Store>> {
        self.inner.lock().unwrap().store.clone()
    }

    pub fn flush(&self) {
        if let Some(store) = self.store() {
            store.flush();
        }
    }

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
        if let Some(store) = st.store.clone() {
            let now = SystemTime::now();
            let micros = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
            st.last_id = micros.max(st.last_id + 1);
            let entry = Entry {
                id: st.last_id,
                at: now,
                kind: clip.kind.clone(),
                mime: clip.mime.clone(),
                name: clip.name.clone(),
                size: clip.data.len() as u64,
                preview: if clip.kind == "text" && !clip.secret { preview(&clip.data) } else { String::new() },
                from: from.map(|ip| match &st.device(ip).name {
                    name if name.is_empty() => ip.to_string(),
                    name => name.clone(),
                }),
                path: None,
                delivered: 0,
                live: Arc::downgrade(clip),
                secret: clip.secret.then(|| Arc::clone(clip)),
            };
            if !clip.secret {
                store.add(&entry, Arc::clone(clip));
            }
            st.entries.push_front(entry);
            if clip.secret {
                let mut n = 0;
                st.entries.retain(|e| {
                    n += usize::from(e.secret.is_some());
                    e.secret.is_none() || n <= MAX_SECRETS
                });
            }
            let mut bytes: u64 = st.entries.iter().map(|e| e.size).sum();
            let mut old = Vec::new();
            while st.entries.len() > MAX_ENTRIES || bytes > MAX_ENTRY_BYTES {
                let Some(e) = st.entries.pop_back() else { break };
                bytes -= e.size;
                old.push(e.id);
            }
            store.delete(old);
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
        st.change(|e| e.from.is_none() && e.is(clip), |e| e.delivered += 1);
        drop(st);
        touch();
    }

    pub fn saved(&self, clip: &Arc<Clip>, path: PathBuf) {
        let mut st = self.inner.lock().unwrap();
        st.change(|e| e.is(clip), |e| e.path = Some(path));
        drop(st);
        touch();
    }

    /// The newest `n` entries, newest first, and how many there are in all.
    pub fn entries(&self, n: usize) -> (Vec<Entry>, usize) {
        let st = self.inner.lock().unwrap();
        (st.entries.iter().take(n).cloned().collect(), st.entries.len())
    }

    pub fn entry(&self, id: u64) -> Option<Entry> {
        self.inner.lock().unwrap().entries.iter().find(|e| e.id == id).cloned()
    }

    /// Takes the clip from memory if it is still there, otherwise from disk.
    pub fn clip(&self, id: u64) -> Option<Arc<Clip>> {
        let e = self.entry(id)?;
        if let Some(clip) = e.secret.clone().or_else(|| e.live.upgrade()) {
            return Some(clip);
        }
        match self.store()?.read(&e) {
            Ok(clip) => {
                let clip = Arc::new(clip);
                // So that deliveries are counted when it is sent again.
                if let Some(e) = self.inner.lock().unwrap().entries.iter_mut().find(|e| e.id == id) {
                    e.live = Arc::downgrade(&clip);
                }
                Some(clip)
            }
            Err(e) => {
                say!("Cannot read from the history: {e}");
                None
            }
        }
    }

    pub fn delete_entry(&self, id: u64) {
        let mut st = self.inner.lock().unwrap();
        st.entries.retain(|e| e.id != id);
        if let Some(store) = &st.store {
            store.delete(vec![id]);
        }
        drop(st);
        touch();
    }

    pub fn devices(&self) -> Vec<(IpAddr, Device)> {
        self.inner.lock().unwrap().devices.iter().map(|(ip, p)| (*ip, p.clone())).collect()
    }

    pub fn totals(&self) -> Totals {
        self.inner.lock().unwrap().totals
    }

    pub fn clear_entries(&self) {
        let mut st = self.inner.lock().unwrap();
        st.entries.clear();
        if let Some(store) = &st.store {
            store.clear(st.last_id);
        }
        drop(st);
        touch();
    }

    /// After a token change nobody is paired any more.
    pub fn forget_devices(&self) {
        self.inner.lock().unwrap().devices.clear();
        touch();
    }
}

impl Inner {
    /// Changes the newest matching entry, on disk too.
    fn change(&mut self, which: impl Fn(&Entry) -> bool, how: impl FnOnce(&mut Entry)) {
        if let Some(e) = self.entries.iter_mut().find(|e| which(e)) {
            how(e);
            if let Some(store) = self.store.as_ref().filter(|_| e.secret.is_none()) {
                store.update(e);
            }
        }
    }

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

    fn clip(text: &str, secret: bool) -> Arc<Clip> {
        Arc::new(Clip {
            kind: "text".into(),
            mime: "text/plain".into(),
            name: "clip.txt".into(),
            hash: String::new(),
            data: text.into(),
            secret,
        })
    }

    fn previews(j: &Journal) -> Vec<String> {
        j.entries(99).0.into_iter().map(|e| e.preview).collect()
    }

    /// Opens the history as a new start of the program would.
    fn reopen(dir: &std::path::Path) -> Journal {
        let j = Journal::default();
        j.open_history(dir.into());
        j.flush(); // the earlier entries are loaded before anything else
        j
    }

    #[test]
    fn history_survives_a_restart() {
        let ip: IpAddr = "10.0.0.2".parse().unwrap();
        let dir = std::env::temp_dir().join(format!("clipsync-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let j = Journal::default();
        j.add(&clip("hello", false), Some(ip));
        assert_eq!(j.entries(9).1, 0, "nothing is kept without a window");
        assert_eq!(j.totals().received_bytes, 5);

        let j = reopen(&dir);
        j.seen(ip, Some(("Pixel", false)));
        j.add(&clip("from\nphone = 1", false), Some(ip));
        let mine = clip("mine", false);
        j.add(&mine, None);
        j.delivered(&mine, ip);
        j.add(&clip("password", true), None);
        assert_eq!(j.entries(9).1, 3);
        j.flush();
        for f in std::fs::read_dir(&dir).unwrap() {
            assert!(!std::fs::read_to_string(f.unwrap().path()).unwrap().contains("password"));
        }

        let j = reopen(&dir);
        assert_eq!(previews(&j), ["mine", "from phone = 1"]);
        let (old, _) = j.entries(9);
        assert_eq!((old[0].delivered, old[0].from.clone()), (1, None));
        assert_eq!(old[1].from.as_deref(), Some("Pixel"));
        assert_eq!(j.clip(old[1].id).unwrap().data, b"from\nphone = 1");
        j.add(&clip("newer", false), None);
        assert_eq!(previews(&j)[0], "newer");
        j.delete_entry(old[0].id);
        j.flush();

        let j = reopen(&dir);
        assert_eq!(previews(&j), ["newer", "from phone = 1"]);
        j.clear_entries();
        j.add(&clip("after", false), None);
        j.flush();
        assert_eq!(previews(&reopen(&dir)), ["after"]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        // The program was killed while clearing.
        std::fs::write(dir.join("cleared"), u64::MAX.to_string()).unwrap();
        assert!(previews(&reopen(&dir)).is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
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

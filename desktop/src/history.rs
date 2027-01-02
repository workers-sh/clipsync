//! Clip history on disk: two files per clip, `<id>.clip` with the data and `<id>.meta`.
//! One thread does all the writing, so that copying never waits for the disk.

use crate::journal::{Entry, say};
use crate::proto::sha256_hex;
use crate::state::Clip;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, UNIX_EPOCH};
use std::{fs, io, thread};

/// Names the newest clip of a history being cleared, so that a restart finishes the job.
const CLEARED: &str = "cleared";

enum Job {
    Write(Box<Entry>, Option<Arc<Clip>>),
    Delete(Vec<u64>),
    Clear(u64),
    Flush(Sender<()>),
}

pub struct Store {
    dir: PathBuf,
    jobs: Sender<Job>,
}

impl Store {
    /// `found` gets the earlier entries, newest first; `cleared` the id of the newest entry to drop.
    pub fn open(
        dir: PathBuf,
        found: impl FnOnce(Vec<Entry>) + Send + 'static,
        cleared: impl Fn(u64) + Send + 'static,
    ) -> Self {
        let (jobs, todo) = channel();
        let folder = dir.clone();
        thread::spawn(move || {
            if let Err(e) = fs::create_dir_all(&folder) {
                say!("Cannot create {}: {e}", folder.display());
            }
            found(load_all(&folder));
            work(&folder, &todo, cleared);
        });
        Self { dir, jobs }
    }

    fn send(&self, job: Job) {
        let _ = self.jobs.send(job); // fails only if the thread is gone
    }

    /// Until it is written, the job keeps the clip alive for `Entry::live`.
    pub fn add(&self, entry: &Entry, clip: Arc<Clip>) {
        self.send(Job::Write(Box::new(entry.clone()), Some(clip)));
    }

    pub fn update(&self, entry: &Entry) {
        self.send(Job::Write(Box::new(entry.clone()), None));
    }

    pub fn delete(&self, ids: Vec<u64>) {
        if !ids.is_empty() {
            self.send(Job::Delete(ids));
        }
    }

    pub fn clear(&self, up_to: u64) {
        self.send(Job::Clear(up_to));
    }

    /// Call before the process exits.
    pub fn flush(&self) {
        let (done, wait) = channel();
        self.send(Job::Flush(done));
        if wait.recv_timeout(Duration::from_secs(30)).is_err() {
            say!("The history was not saved in time");
        }
    }

    pub fn read(&self, e: &Entry) -> io::Result<Clip> {
        let data = fs::read(self.dir.join(format!("{}.clip", e.id)))?;
        Ok(Clip {
            kind: e.kind.clone(),
            mime: e.mime.clone(),
            name: e.name.clone(),
            hash: sha256_hex(&data),
            data,
            secret: false,
        })
    }
}

fn work(dir: &Path, todo: &Receiver<Job>, cleared: impl Fn(u64)) {
    for job in todo {
        match job {
            Job::Write(e, clip) => {
                if let Err(err) = write(dir, &e, clip.as_deref()) {
                    say!("Cannot save to the history: {err}");
                }
            }
            Job::Delete(ids) => ids.into_iter().for_each(|id| delete(dir, id)),
            Job::Clear(up_to) => {
                cleared(up_to);
                clear(dir, up_to);
            }
            Job::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

fn write(dir: &Path, e: &Entry, clip: Option<&Clip>) -> io::Result<()> {
    let meta = dir.join(format!("{}.meta", e.id));
    match clip {
        Some(clip) => fs::write(dir.join(format!("{}.clip", e.id)), &clip.data)?,
        None if !meta.exists() => return Ok(()), // deleted meanwhile
        None => {}
    }
    // The meta file comes last and in one step: a clip without one is incomplete.
    let tmp = dir.join("meta.tmp");
    retry(|| fs::write(&tmp, render(e)))?;
    retry(|| fs::rename(&tmp, &meta))
}

/// On Windows an antivirus or a backup may hold a file for a moment.
fn retry(mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..10 {
        match step() {
            Err(e) if e.kind() != io::ErrorKind::NotFound => thread::sleep(Duration::from_millis(50)),
            done => return done,
        }
    }
    step()
}

fn clear(dir: &Path, up_to: u64) {
    let note = dir.join(CLEARED);
    if let Err(e) = retry(|| fs::write(&note, up_to.to_string())) {
        say!("Cannot note that the history was cleared: {e}");
    }
    files(dir).into_iter().map(|(id, _)| id).filter(|id| *id <= up_to).for_each(|id| delete(dir, id));
    let _ = retry(|| fs::remove_file(&note));
}

fn delete(dir: &Path, id: u64) {
    for ext in ["meta", "clip"] {
        match retry(|| fs::remove_file(dir.join(format!("{id}.{ext}")))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => say!("Cannot delete from the history: {e}"),
            _ => {}
        }
    }
}

/// Our files only: the id and whether it is a meta file.
fn files(dir: &Path) -> Vec<(u64, bool)> {
    let Ok(list) = fs::read_dir(dir) else { return Vec::new() };
    list.flatten()
        .filter_map(|f| {
            let name = f.file_name().into_string().ok()?;
            let (id, ext) = name.split_once('.')?;
            matches!(ext, "meta" | "clip").then_some((id.parse().ok()?, ext == "meta"))
        })
        .collect()
}

fn load_all(dir: &Path) -> Vec<Entry> {
    if let Some(up_to) = fs::read_to_string(dir.join(CLEARED)).ok().and_then(|s| s.parse().ok()) {
        clear(dir, up_to);
    }
    let files = files(dir);
    // A meta file that cannot be read now may be readable next time, so its clip stays.
    let whole: HashSet<_> = files.iter().filter(|(_, is_meta)| *is_meta).map(|(id, _)| *id).collect();
    let mut entries: Vec<_> = whole
        .iter()
        .filter_map(|id| parse(*id, &fs::read_to_string(dir.join(format!("{id}.meta"))).ok()?))
        .collect();
    for (id, _) in files.iter().filter(|(id, is_meta)| !is_meta && !whole.contains(id)) {
        delete(dir, *id);
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.id));
    entries
}

fn render(e: &Entry) -> String {
    let line = |key: &str, value: &str| {
        let value: String = value.chars().filter(|c| !c.is_control()).collect();
        format!("{key}={value}\n")
    };
    let mut out = [
        line("at", &e.at.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis().to_string()),
        line("kind", &e.kind),
        line("mime", &e.mime),
        line("name", &e.name),
        line("size", &e.size.to_string()),
        line("preview", &e.preview),
        line("delivered", &e.delivered.to_string()),
    ]
    .concat();
    if let Some(from) = &e.from {
        out += &line("from", from);
    }
    if let Some(path) = &e.path {
        out += &line("path", &path.to_string_lossy());
    }
    out
}

fn parse(id: u64, text: &str) -> Option<Entry> {
    let get = |key: &str| {
        text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v.to_string())
    };
    Some(Entry {
        id,
        at: UNIX_EPOCH + Duration::from_millis(get("at")?.parse().ok()?),
        kind: get("kind")?,
        mime: get("mime")?,
        name: get("name")?,
        size: get("size")?.parse().ok()?,
        preview: get("preview")?,
        delivered: get("delivered")?.parse().ok()?,
        from: get("from"),
        path: get("path").map(PathBuf::from),
        live: Weak::new(),
        secret: None,
    })
}

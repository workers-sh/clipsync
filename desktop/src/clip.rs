//! Moves clips between the system clipboard and the sync state.

use crate::App;
use crate::config::home;
use crate::journal::say;
use crate::proto::{MAX_BYTES, sha256_hex};
use crate::state::Clip;
use crate::watch::Watcher;
use arboard::{Clipboard, ImageData};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ColorType, ImageEncoder};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

pub const TICK: Duration = Duration::from_millis(150);
/// Used where the system has no change notifications.
const POLL: Duration = Duration::from_millis(500);
/// The app that copied may not be ready to hand the data over at once.
const READ_ATTEMPTS: u8 = 5;

pub struct ClipLoop {
    app: Arc<App>,
    clipboard: Clipboard,
    watcher: Watcher,
    count: Option<u64>,
    attempts: u8,
    next_poll: Instant,
    /// Identifies what is in the clipboard now, so it is neither re-encoded nor echoed.
    signature: String,
    /// The last password we put there ourselves; the system does not mark it as one.
    secret: String,
}

/// What was found in the clipboard, before the costly part of preparing it.
enum Found {
    File(PathBuf),
    Image(ImageData<'static>),
    Text(String),
    /// Something we deliberately do not send.
    Ignored(&'static str),
}

impl ClipLoop {
    pub fn new(app: Arc<App>) -> Result<Self, arboard::Error> {
        let watcher = Watcher::new();
        let mut me = Self {
            app,
            clipboard: Clipboard::new()?,
            count: watcher.count(),
            watcher,
            attempts: 0,
            next_poll: Instant::now(),
            signature: String::new(),
            secret: String::new(),
        };
        // What was copied before the start is not news.
        if let Some((_, signature)) = me.find() {
            me.signature = signature;
        }
        Ok(me)
    }

    pub fn run(mut self) -> ! {
        loop {
            self.tick();
            thread::sleep(TICK);
        }
    }

    pub fn tick(&mut self) {
        // What the user picked in the window goes to the clipboard, but not to the phones.
        let picked = std::mem::take(&mut *self.app.picked.lock().unwrap());
        let inbound = std::iter::from_fn(|| self.app.state.take_inbound()).collect::<Vec<_>>();
        for clip in picked.into_iter().chain(inbound) {
            match self.apply(&clip) {
                Ok(signature) => {
                    if clip.secret {
                        self.secret.clone_from(&signature);
                    }
                    self.signature = signature;
                }
                Err(e) => say!("Cannot apply {} '{}': {e}", clip.kind, clip.name),
            }
            if cfg!(any(target_os = "macos", target_os = "windows")) {
                self.count = self.watcher.count();
            }
        }

        let count = self.watcher.count();
        let changed = count.is_some() && count != self.count;
        self.count = count;
        let forced = self.app.send_now.swap(false, Ordering::Relaxed);
        if forced {
            self.signature.clear();
        }
        if changed || forced {
            self.attempts = READ_ATTEMPTS;
        } else if count.is_none() && Instant::now() >= self.next_poll {
            self.attempts = 1;
            self.next_poll = Instant::now() + POLL;
        }
        if self.attempts == 0 {
            return;
        }
        if self.app.skip_sensitive.load(Ordering::Relaxed) && self.watcher.is_sensitive() {
            self.attempts = 0;
            return;
        }
        let Some((found, signature)) = self.find() else {
            self.attempts -= 1;
            return;
        };
        self.attempts = 0;
        // macOS counts real copies only, so copying the same thing again re-sends it.
        // Elsewhere clipboard managers also bump the counter.
        let recopied = changed && cfg!(target_os = "macos");
        if signature == self.signature && !recopied {
            return;
        }
        let secret = signature == self.secret || self.watcher.is_sensitive();
        self.signature = signature;
        if self.app.state.is_paused() || secret && self.app.skip_sensitive.load(Ordering::Relaxed) {
            return;
        }
        match prepare(found) {
            Ok(mut clip) => {
                clip.secret = secret;
                self.app.state.publish(Arc::new(clip));
            }
            Err(why) => say!("Not sent: {why}"),
        }
    }

    fn find(&mut self) -> Option<(Found, String)> {
        // Files first: file managers also offer the file name as text.
        if let Ok(files) = self.clipboard.get().file_list()
            && !files.is_empty()
        {
            let signature = format!("files:{files:?}:{:?}", file_stamp(&files[0]));
            let found = match <[PathBuf; 1]>::try_from(files) {
                Ok([file]) if file.is_file() => Found::File(file),
                Ok(_) => Found::Ignored("folders are not supported"),
                Err(_) => Found::Ignored("several files were copied at once"),
            };
            return Some((found, signature));
        }
        if let Ok(img) = self.clipboard.get_image() {
            let signature = image_signature(&img);
            return Some((Found::Image(img), signature));
        }
        let text = self.clipboard.get_text().ok()?;
        let signature = text_signature(&text);
        Some((Found::Text(text), signature))
    }

    /// Puts a received clip into the clipboard and returns its signature.
    fn apply(&mut self, clip: &Arc<Clip>) -> Result<String, String> {
        let err = |e: arboard::Error| e.to_string();
        if clip.kind == "text" {
            let text = String::from_utf8(clip.data.clone()).map_err(|e| e.to_string())?;
            let signature = text_signature(&text);
            self.clipboard.set_text(text).map_err(err)?;
            return Ok(signature);
        }
        if clip.kind == "image"
            && let Ok(img) = image::load_from_memory(&clip.data)
        {
            let rgba = img.to_rgba8();
            let img = ImageData {
                width: rgba.width() as usize,
                height: rgba.height() as usize,
                bytes: Cow::Owned(rgba.into_raw()),
            };
            let signature = image_signature(&img);
            self.clipboard.set_image(img).map_err(err)?;
            return Ok(signature);
        }
        // Files, and images we cannot decode (HEIC, GIF, BMP...).
        let dir = downloads_dir();
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(&clip.name);
        fs::write(&path, &clip.data).map_err(|e| e.to_string())?;
        say!("Saved {}", path.display());
        self.app.state.journal.saved(clip, path.clone());
        let files = [path];
        if self.clipboard.set().file_list(&files).is_ok() {
            return Ok(format!("files:{files:?}:{:?}", file_stamp(&files[0])));
        }
        let text = files[0].to_string_lossy().into_owned();
        let signature = text_signature(&text);
        self.clipboard.set_text(text).map_err(err)?;
        Ok(signature)
    }
}

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)))
}

fn text_signature(text: &str) -> String {
    format!("text:{}", sha256_hex(text.as_bytes()))
}

fn image_signature(img: &ImageData) -> String {
    format!("image:{}x{}:{}", img.width, img.height, sha256_hex(&img.bytes))
}

/// Prepares a file the user handed to the window.
#[cfg(target_os = "windows")]
pub fn prepare_file(path: PathBuf) -> Result<Clip, String> {
    if !path.is_file() {
        return Err("folders are not supported".into());
    }
    prepare(Found::File(path))
}

fn prepare(found: Found) -> Result<Clip, String> {
    let (kind, mime, name, data) = match found {
        Found::Ignored(why) => return Err(why.into()),
        Found::Text(text) => ("text", "text/plain", "clip.txt".to_string(), text.into_bytes()),
        Found::Image(img) => {
            let mut png = Vec::new();
            PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub)
                .write_image(&img.bytes, img.width as u32, img.height as u32, ColorType::Rgba8.into())
                .map_err(|e| e.to_string())?;
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            ("image", "image/png", format!("Screenshot_{}.png", now.as_secs()), png)
        }
        Found::File(path) => {
            // Check before reading: it may be a huge video.
            let len = fs::metadata(&path).map_err(|e| e.to_string())?.len();
            if len > MAX_BYTES as u64 {
                return Err(format!("{} is over the 25 MB limit", path.display()));
            }
            let (kind, mime) = kind_and_mime(&path);
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file.bin");
            let data = fs::read(&path).map_err(|e| e.to_string())?;
            (kind, mime, sanitize_filename(name), data)
        }
    };
    if data.is_empty() {
        return Err("it is empty".into());
    }
    if data.len() > MAX_BYTES {
        return Err(format!("{name} is over the 25 MB limit"));
    }
    Ok(Clip {
        kind: kind.into(),
        mime: mime.into(),
        name,
        hash: sha256_hex(&data),
        data,
        secret: false,
    })
}

pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("clip.bin");
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn kind_and_mime(path: &Path) -> (&'static str, &'static str) {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => ("image", "image/png"),
        "jpg" | "jpeg" => ("image", "image/jpeg"),
        "webp" => ("image", "image/webp"),
        "gif" => ("image", "image/gif"),
        "heic" | "heif" => ("image", "image/heic"),
        "bmp" => ("image", "image/bmp"),
        "mp4" | "m4v" => ("file", "video/mp4"),
        "mov" => ("file", "video/quicktime"),
        "webm" => ("file", "video/webm"),
        "mkv" => ("file", "video/x-matroska"),
        "pdf" => ("file", "application/pdf"),
        "mp3" => ("file", "audio/mpeg"),
        "wav" => ("file", "audio/wav"),
        "zip" => ("file", "application/zip"),
        _ => ("file", "application/octet-stream"),
    }
}

pub fn downloads_dir() -> PathBuf {
    home().join("Downloads").join("ClipSync")
}

/// Deletes received files older than the setting; 0 keeps them forever.
pub fn start_cleanup(app: Arc<App>) {
    thread::spawn(move || {
        loop {
            let keep_hours = app.config().keep_hours;
            if keep_hours > 0 {
                let max_age = Duration::from_secs(keep_hours.saturating_mul(3600));
                let removed = remove_older(&downloads_dir(), max_age);
                if removed > 0 {
                    say!("Removed {removed} received file(s) older than {keep_hours} h");
                }
            }
            // Often enough for a changed setting to take effect soon.
            thread::sleep(Duration::from_secs(600));
        }
    });
}

pub fn remove_older(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            e.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.modified()
                        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > max_age))
            })
        })
        .filter(|e| fs::remove_file(e.path()).is_ok())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_the_folder() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(".."), "clip.bin");
        assert_eq!(sanitize_filename(""), "clip.bin");
        assert_eq!(sanitize_filename("a b.txt"), "a_b.txt");
    }

    #[test]
    fn prepare_refuses_what_we_do_not_send() {
        assert!(prepare(Found::Ignored("several files")).is_err());
        assert!(prepare(Found::Text(String::new())).is_err());
        assert!(prepare(Found::Text("x".repeat(MAX_BYTES + 1))).is_err());
        assert_eq!(prepare(Found::Text("hi".into())).unwrap().data, b"hi");
    }
}

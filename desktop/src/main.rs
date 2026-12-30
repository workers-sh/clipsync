use arboard::{Clipboard, ImageData};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ColorType, ImageEncoder};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HTTP_PORT: u16 = 45891;
const DISC_PORT: u16 = 45890;
const MAX_BYTES: usize = 25 * 1024 * 1024; // 25 MB limit
const POLL_INTERVAL_MS: u64 = 150;

#[derive(Clone)]
struct ClipPayload {
    seq: u64,
    clip_type: String, // "text" | "image" | "file"
    mime: String,
    name: String,
    hash: String,
    data: Vec<u8>,
}

struct InnerState {
    next_seq: u64,
    last_inbound_hash: String,
    last_inbound_at: Option<std::time::Instant>,
    latest_outbound: Option<ClipPayload>,
    pending_inbound: Option<ClipPayload>,
}

struct SyncState {
    token: String,
    device_id: String,
    inner: Mutex<InnerState>,
    outbound_cv: Condvar,
}

impl SyncState {
    fn new(token: String, device_id: String) -> Self {
        Self {
            token,
            device_id,
            inner: Mutex::new(InnerState {
                next_seq: 1,
                last_inbound_hash: String::new(),
                last_inbound_at: None,
                latest_outbound: None,
                pending_inbound: None,
            }),
            outbound_cv: Condvar::new(),
        }
    }

    fn publish_outbound(&self, mut payload: ClipPayload) {
        let mut st = self.inner.lock().unwrap();
        // Suppress echo if this exact payload was just received from phone within 4s
        if st.last_inbound_hash == payload.hash {
            if let Some(t) = st.last_inbound_at {
                if t.elapsed() < Duration::from_secs(4) {
                    return;
                }
            }
        }
        payload.seq = st.next_seq;
        st.next_seq += 1;
        eprintln!(
            "[ClipSync] Queued outbound #{} {} '{}' ({} bytes, hash={})",
            payload.seq,
            payload.clip_type,
            payload.name,
            payload.data.len(),
            &payload.hash[..8.min(payload.hash.len())]
        );
        st.latest_outbound = Some(payload);
        self.outbound_cv.notify_all();
    }

    fn current_seq(&self) -> u64 {
        let st = self.inner.lock().unwrap();
        st.latest_outbound.as_ref().map(|i| i.seq).unwrap_or(0)
    }

    fn wait_outbound(&self, since_seq: u64, timeout: Duration) -> Option<ClipPayload> {
        let mut st = self.inner.lock().unwrap();
        let start = std::time::Instant::now();
        loop {
            if let Some(ref item) = st.latest_outbound {
                if item.seq > since_seq {
                    return Some(item.clone());
                }
            }
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return None;
            }
            let (guard, res) = self.outbound_cv.wait_timeout(st, timeout - elapsed).unwrap();
            st = guard;
            if res.timed_out() {
                if let Some(ref item) = st.latest_outbound {
                    if item.seq > since_seq {
                        return Some(item.clone());
                    }
                }
                return None;
            }
        }
    }

    fn enqueue_inbound(&self, payload: ClipPayload) -> bool {
        let mut st = self.inner.lock().unwrap();
        if st.last_inbound_hash == payload.hash {
            if let Some(t) = st.last_inbound_at {
                if t.elapsed() < Duration::from_secs(2) {
                    return false;
                }
            }
        }
        st.last_inbound_hash = payload.hash.clone();
        st.last_inbound_at = Some(std::time::Instant::now());
        st.pending_inbound = Some(payload);
        true
    }

    fn take_inbound(&self) -> Option<ClipPayload> {
        let mut st = self.inner.lock().unwrap();
        st.pending_inbound.take()
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let res = hasher.finalize();
    let mut s = String::with_capacity(64);
    for b in res {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

fn unix_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn downloads_dir() -> PathBuf {
    let home = env::var("HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("Downloads").join("ClipSync")
}

fn sanitize_filename(name: &str) -> String {
    let base = PathBuf::from(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("clip.bin")
        .to_string();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "clip.bin".to_string()
    } else {
        cleaned
    }
}

// MARK: - UDP Discovery Broadcaster + Responder
fn detect_subnet_broadcast() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    if let SocketAddr::V4(v4) = sock.local_addr().ok()? {
        let oct = v4.ip().octets();
        return Some(format!("{}.{}.{}.255:{}", oct[0], oct[1], oct[2], DISC_PORT));
    }
    None
}

fn start_discovery_broadcaster(state: Arc<SyncState>) {
    thread::spawn(move || {
        let sock = match UdpSocket::bind(("0.0.0.0", DISC_PORT))
            .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[ClipSync] UDP bind failed: {e}");
                return;
            }
        };
        let _ = sock.set_broadcast(true);
        let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
        let payload = format!(
            "{{\"id\":\"{}\",\"port\":{},\"token\":\"{}\"}}",
            state.device_id, HTTP_PORT, state.token
        );
        let global_target = format!("255.255.255.255:{}", DISC_PORT);
        let mut buf = [0u8; 512];
        loop {
            let _ = sock.send_to(payload.as_bytes(), &global_target);
            if let Some(sub) = detect_subnet_broadcast() {
                let _ = sock.send_to(payload.as_bytes(), &sub);
            }
            // Wait up to 3s while also replying immediately to active phone discovery probes
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                match sock.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        if let Ok(msg) = std::str::from_utf8(&buf[..n]) {
                            if msg.contains("\"discover\":true")
                                && msg.contains(&format!("\"token\":\"{}\"", state.token))
                            {
                                let _ = sock.send_to(payload.as_bytes(), src);
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    });
}

// MARK: - HTTP Server (POST /clip + long-poll GET /pull)
fn start_http_server(state: Arc<SyncState>) {
    thread::spawn(move || {
        let listener = match TcpListener::bind(("0.0.0.0", HTTP_PORT)) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[ClipSync] HTTP bind :{} failed: {e}", HTTP_PORT);
                std::process::exit(1);
            }
        };
        eprintln!("[ClipSync] HTTP server listening on :{}", HTTP_PORT);
        for stream in listener.incoming() {
            match stream {
                Ok(s) => {
                    let st = Arc::clone(&state);
                    thread::spawn(move || handle_client(s, st));
                }
                Err(_) => continue,
            }
        }
    });
}

fn write_response(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
    let mut head = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        status,
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{}: {}\r\n", k, v));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
}

fn handle_client(mut stream: TcpStream, state: Arc<SyncState>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let peer: String = stream
        .peer_addr()
        .map(|a: SocketAddr| a.ip().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        write_response(&mut stream, "400 Bad Request", &[], b"bad request");
        return;
    }
    let method = parts[0];
    let path = parts[1];

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if method == "GET" && path == "/" {
        write_response(&mut stream, "200 OK", &[], b"clipsync-rust");
        return;
    }

    if headers.get("x-clip-token").map(|s| s.as_str()) != Some(state.token.as_str()) {
        write_response(&mut stream, "403 Forbidden", &[], b"bad token");
        return;
    }

    // Long-poll GET /pull
    if method == "GET" && path.starts_with("/pull") {
        // Initial handshake on phone boot/restart: sync current seq without pushing stale clip
        if headers.get("x-clip-init").map(|s| s.as_str()) == Some("1") {
            let cur_seq = state.current_seq().to_string();
            write_response(&mut stream, "204 No Content", &[("X-Clip-Seq", &cur_seq)], b"");
            return;
        }
        let since_seq: u64 = headers
            .get("x-clip-since-seq")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if let Some(item) = state.wait_outbound(since_seq, Duration::from_secs(25)) {
            let seq_str = item.seq.to_string();
            write_response(
                &mut stream,
                "200 OK",
                &[
                    ("X-Clip-Seq", &seq_str),
                    ("X-Clip-Type", &item.clip_type),
                    ("X-Clip-Mime", &item.mime),
                    ("X-Clip-Name", &item.name),
                    ("X-Clip-Hash", &item.hash),
                ],
                &item.data,
            );
            eprintln!(
                "[ClipSync] Delivered #{} {} '{}' ({} bytes) -> {}",
                item.seq,
                item.clip_type,
                item.name,
                item.data.len(),
                peer
            );
        } else {
            write_response(&mut stream, "204 No Content", &[], b"");
        }
        return;
    }

    // Inbound POST /clip
    if method == "POST" && path == "/clip" {
        let content_len: usize = headers
            .get("content-length")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if content_len == 0 || content_len > MAX_BYTES {
            write_response(&mut stream, "413 Payload Too Large", &[], b"too large");
            return;
        }
        let mut body = vec![0u8; content_len];
        if reader.read_exact(&mut body).is_err() {
            return;
        }

        let clip_type = headers
            .get("x-clip-type")
            .cloned()
            .unwrap_or_else(|| "text".to_string());
        let mime = headers
            .get("x-clip-mime")
            .cloned()
            .unwrap_or_else(|| "text/plain".to_string());
        let name = sanitize_filename(
            headers
                .get("x-clip-name")
                .map(|s| s.as_str())
                .unwrap_or("clip.bin"),
        );
        let hash = sha256_hex(&body);

        let payload = ClipPayload {
            seq: 0,
            clip_type: clip_type.clone(),
            mime,
            name,
            hash,
            data: body,
        };
        if state.enqueue_inbound(payload) {
            eprintln!("[ClipSync] Received {} ({} bytes) from {}", clip_type, content_len, peer);
            write_response(&mut stream, "200 OK", &[], b"ok");
        } else {
            write_response(&mut stream, "200 OK", &[], b"dup");
        }
        return;
    }

    write_response(&mut stream, "404 Not Found", &[], b"not found");
}

fn mime_and_type_for_path(path: &PathBuf) -> (&'static str, &'static str) {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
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

struct LocalWatchCache {
    last_hash: String,
    last_img_raw_hash: String,
    last_file_sig: Option<(PathBuf, u64, SystemTime)>,
}

#[cfg(target_os = "macos")]
fn macos_pasteboard_change_count() -> Option<isize> {
    use std::ffi::{c_char, c_void};
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend(obj: *mut c_void, sel: *mut c_void) -> *mut c_void;
    }
    unsafe {
        let cls = objc_getClass(c"NSPasteboard".as_ptr());
        if cls.is_null() {
            return None;
        }
        let pb = objc_msgSend(cls, sel_registerName(c"generalPasteboard".as_ptr()));
        if pb.is_null() {
            return None;
        }
        let count = objc_msgSend(pb, sel_registerName(c"changeCount".as_ptr())) as isize;
        Some(count)
    }
}

#[cfg(not(target_os = "macos"))]
fn macos_pasteboard_change_count() -> Option<isize> {
    None
}

// MARK: - Main thread Clipboard Loop (safe for macOS AppKit / Linux Wayland / Windows)
fn run_clipboard_loop(state: Arc<SyncState>) {
    let mut clipboard = match Clipboard::new() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[ClipSync] Failed to open system clipboard: {e}");
            std::process::exit(1);
        }
    };

    let mut cache = LocalWatchCache {
        last_hash: String::new(),
        last_img_raw_hash: String::new(),
        last_file_sig: None,
    };

    // Snapshot initial clipboard so we don't blast old content on boot
    let mut last_change_count = macos_pasteboard_change_count();
    if let Some(initial) = read_local_clipboard(&mut clipboard, &mut cache) {
        cache.last_hash = initial.hash;
    }

    loop {
        // 1. Apply any inbound item from phone
        if let Some(item) = state.take_inbound() {
            apply_inbound_to_clipboard(&mut clipboard, &item, &mut cache);
            cache.last_hash = item.hash;
            last_change_count = macos_pasteboard_change_count();
        }

        // 2. Check local clipboard only when changed (0% CPU on macOS via NSPasteboard.changeCount)
        let current_cc = macos_pasteboard_change_count();
        let explicit_change = match (current_cc, last_change_count) {
            (Some(cur), Some(prev)) => cur != prev,
            _ => false,
        };
        let should_read = match (current_cc, last_change_count) {
            (Some(cur), Some(prev)) => cur != prev,
            _ => true,
        };
        if should_read {
            last_change_count = current_cc;
            if explicit_change {
                // User explicitly pressed Cmd+C: allow re-sending even the same file/image/text
                cache.last_file_sig = None;
                cache.last_img_raw_hash.clear();
            }
            if let Some(local) = read_local_clipboard(&mut clipboard, &mut cache) {
                if explicit_change || local.hash != cache.last_hash {
                    cache.last_hash = local.hash.clone();
                    state.publish_outbound(local);
                }
            }
        }

        thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    }
}

fn read_local_clipboard(clipboard: &mut Clipboard, cache: &mut LocalWatchCache) -> Option<ClipPayload> {
    // 1. Files first (Finder / Explorer / file manager copy puts filename into plain text too)
    if let Ok(files) = clipboard.get().file_list() {
        if !files.is_empty() {
            let path = files.into_iter().find(|p| p.is_file())?;
            let meta = fs::metadata(&path).ok()?;
            let len = meta.len();
            if len == 0 || len as usize > MAX_BYTES {
                return None;
            }
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            let sig = (path.clone(), len, mtime);
            if cache.last_file_sig.as_ref() == Some(&sig) {
                return None;
            }
            let data = fs::read(&path).ok()?;
            if data.is_empty() || data.len() > MAX_BYTES {
                return None;
            }
            cache.last_file_sig = Some(sig);
            cache.last_img_raw_hash.clear();
            let (clip_type, mime) = mime_and_type_for_path(&path);
            let name = sanitize_filename(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file.bin"),
            );
            let hash = sha256_hex(&data);
            return Some(ClipPayload {
                seq: 0,
                clip_type: clip_type.to_string(),
                mime: mime.to_string(),
                name,
                hash,
                data,
            });
        }
    }

    // 2. Raw image (screenshots, browser "Copy Image", etc.)
    if let Ok(img) = clipboard.get_image() {
        let raw_hash = sha256_hex(&img.bytes);
        if raw_hash == cache.last_img_raw_hash {
            return None;
        }
        let mut png_bytes = Vec::with_capacity((img.width * img.height).min(4 * 1024 * 1024));
        let encoder = PngEncoder::new_with_quality(
            &mut png_bytes,
            CompressionType::Fast,
            FilterType::Sub,
        );
        if encoder
            .write_image(
                &img.bytes,
                img.width as u32,
                img.height as u32,
                ColorType::Rgba8.into(),
            )
            .is_ok()
            && !png_bytes.is_empty()
            && png_bytes.len() <= MAX_BYTES
        {
            cache.last_img_raw_hash = raw_hash;
            cache.last_file_sig = None;
            let hash = sha256_hex(&png_bytes);
            return Some(ClipPayload {
                seq: 0,
                clip_type: "image".to_string(),
                mime: "image/png".to_string(),
                name: format!("Screenshot_{}.png", unix_ts()),
                hash,
                data: png_bytes,
            });
        }
        return None;
    }

    // 3. Plain text last
    if let Ok(text) = clipboard.get_text() {
        if !text.is_empty() && text.len() <= MAX_BYTES {
            cache.last_file_sig = None;
            cache.last_img_raw_hash.clear();
            let bytes = text.into_bytes();
            let hash = sha256_hex(&bytes);
            return Some(ClipPayload {
                seq: 0,
                clip_type: "text".to_string(),
                mime: "text/plain".to_string(),
                name: "clip.txt".to_string(),
                hash,
                data: bytes,
            });
        }
    }

    None
}

fn apply_inbound_to_clipboard(
    clipboard: &mut Clipboard,
    item: &ClipPayload,
    cache: &mut LocalWatchCache,
) {
    match item.clip_type.as_str() {
        "text" => {
            cache.last_file_sig = None;
            cache.last_img_raw_hash.clear();
            if let Ok(s) = String::from_utf8(item.data.clone()) {
                if let Err(e) = clipboard.set_text(s) {
                    eprintln!("[ClipSync] set_text error: {e}");
                }
            }
        }
        "image" => {
            if let Ok(dyn_img) = image::load_from_memory(&item.data) {
                let rgba = dyn_img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let raw = rgba.into_raw();
                let raw_hash = sha256_hex(&raw);
                let img_data = ImageData {
                    width: w as usize,
                    height: h as usize,
                    bytes: Cow::Owned(raw),
                };
                if let Err(e) = clipboard.set_image(img_data) {
                    eprintln!("[ClipSync] set_image error: {e}");
                } else {
                    cache.last_img_raw_hash = raw_hash;
                    cache.last_file_sig = None;
                }
            }
        }
        _ => {
            let dir = downloads_dir();
            let _ = fs::create_dir_all(&dir);
            let dst = dir.join(&item.name);
            if let Err(e) = fs::write(&dst, &item.data) {
                eprintln!("[ClipSync] Failed saving file {:?}: {e}", dst);
            } else {
                eprintln!("[ClipSync] Saved file -> {:?}", dst);
                if let Ok(meta) = fs::metadata(&dst) {
                    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                    cache.last_file_sig = Some((dst.clone(), meta.len(), mtime));
                }
                cache.last_img_raw_hash.clear();
                if clipboard.set().file_list(&[dst.clone()]).is_err() {
                    let _ = clipboard.set_text(dst.to_string_lossy().to_string());
                }
            }
        }
    }
}

fn start_daily_cleanup() {
    thread::spawn(|| {
        let max_age = Duration::from_secs(24 * 3600);
        loop {
            let dir = downloads_dir();
            if let Ok(entries) = fs::read_dir(&dir) {
                let now = SystemTime::now();
                let mut removed = 0usize;
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() {
                        if let Ok(meta) = entry.metadata() {
                            if let Ok(mtime) = meta.modified() {
                                if now.duration_since(mtime).unwrap_or_default() > max_age {
                                    if fs::remove_file(&path).is_ok() {
                                        removed += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                if removed > 0 {
                    eprintln!("[ClipSync] Auto-cleanup removed {} old file(s) from {:?}", removed, dir);
                }
            }
            thread::sleep(Duration::from_secs(6 * 3600));
        }
    });
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut token = env::var("CLIPSYNC_TOKEN").unwrap_or_else(|_| "clipsync-local-secret".to_string());
    let mut device_id = format!("desktop-{}", env::consts::OS);

    let mut i = 1;
    while i < args.len() {
        if args[i] == "--token" && i + 1 < args.len() {
            token = args[i + 1].clone();
            i += 2;
        } else if args[i] == "--id" && i + 1 < args.len() {
            device_id = args[i + 1].clone();
            i += 2;
        } else {
            i += 1;
        }
    }

    eprintln!(
        "[ClipSync] Rust daemon starting (id={}, HTTP :{}, UDP :{}, limit {} MB)",
        device_id,
        HTTP_PORT,
        DISC_PORT,
        MAX_BYTES / 1024 / 1024
    );

    let state = Arc::new(SyncState::new(token, device_id));
    start_daily_cleanup();
    start_discovery_broadcaster(Arc::clone(&state));
    start_http_server(Arc::clone(&state));
    run_clipboard_loop(state);
}

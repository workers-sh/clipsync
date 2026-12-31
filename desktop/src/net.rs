//! UDP discovery and the HTTP endpoints the phone talks to.

use crate::clip::sanitize_filename;
use crate::proto::{self, DISC_PORT, HTTP_PORT, Header, Keys, MAX_BYTES, MAX_FRAME};
use crate::state::{Accepted, Clip, SyncState};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CONNS: usize = 64;
const MAX_CONNS_PER_IP: usize = 16;
const MAX_HEAD: u64 = 8 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_TIMEOUT: Duration = Duration::from_secs(120);
const PULL_WAIT: Duration = Duration::from_secs(25);
/// How far a request's timestamp may be from our clock.
const REPLAY_WINDOW_MS: u64 = 120_000;

pub struct Server {
    keys: Keys,
    id: String,
    state: Arc<SyncState>,
    /// Changes on every start, so the phone notices that sequence numbers restarted.
    epoch: String,
    started: Instant,
    seen: Mutex<HashMap<Vec<u8>, u64>>,
    conns: Mutex<HashMap<IpAddr, usize>>,
}

impl Server {
    pub fn new(keys: Keys, id: String, state: Arc<SyncState>) -> Arc<Self> {
        Arc::new(Self {
            keys,
            id,
            state,
            epoch: proto::hex(&proto::random::<16>()),
            started: Instant::now(),
            seen: Mutex::default(),
            conns: Mutex::default(),
        })
    }

    pub fn start(self: &Arc<Self>) -> std::io::Result<()> {
        let listener = TcpListener::bind(("0.0.0.0", HTTP_PORT))?;
        eprintln!("[ClipSync] Listening on :{HTTP_PORT}");
        let srv = Arc::clone(self);
        thread::spawn(move || srv.accept_loop(listener));
        let srv = Arc::clone(self);
        thread::spawn(move || srv.discovery_loop());
        Ok(())
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    // MARK: - Discovery

    fn discovery_loop(&self) {
        let sock = match UdpSocket::bind(("0.0.0.0", DISC_PORT)).or_else(|_| UdpSocket::bind("0.0.0.0:0")) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[ClipSync] UDP bind failed: {e}");
                return;
            }
        };
        let _ = sock.set_broadcast(true);
        let mut buf = [0u8; 512];
        loop {
            let beacon = self.keys.beacon(HTTP_PORT, &self.id);
            let _ = sock.send_to(&beacon, ("255.255.255.255", DISC_PORT));
            if let Some(subnet) = subnet_broadcast() {
                let _ = sock.send_to(&beacon, subnet);
            }
            // Until the next beacon, answer phones that are looking for us.
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                let _ = sock.set_read_timeout(Some(left));
                match sock.recv_from(&mut buf) {
                    Ok((n, src)) => {
                        if let Some(nonce) = self.keys.parse_probe(&buf[..n]) {
                            let _ = sock.send_to(&self.keys.reply(&nonce, HTTP_PORT, &self.id), src);
                        }
                    }
                    // Windows reports ICMP errors here; do not spin on them.
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        }
    }

    // MARK: - HTTP

    fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                thread::sleep(Duration::from_millis(50));
                continue;
            };
            let Ok(ip) = stream.peer_addr().map(|a| a.ip()) else {
                continue;
            };
            {
                let mut conns = self.conns.lock().unwrap();
                let total: usize = conns.values().sum();
                let mine = conns.entry(ip).or_default();
                if total >= MAX_CONNS || *mine >= MAX_CONNS_PER_IP {
                    if *mine == 0 {
                        conns.remove(&ip);
                    }
                    continue;
                }
                *mine += 1;
            }
            let srv = Arc::clone(&self);
            let slot = ConnSlot { srv, ip };
            // On a failed spawn the closure is dropped, and the slot with it.
            let _ = thread::Builder::new().spawn(move || {
                let _ = slot.srv.handle(stream, slot.ip);
            });
        }
    }

    fn handle(&self, mut stream: TcpStream, peer: IpAddr) -> std::io::Result<()> {
        stream.set_write_timeout(Some(Duration::from_secs(60)))?;
        let head_deadline = Instant::now() + HEAD_TIMEOUT;
        let mut reader = BufReader::new(Deadline {
            stream: stream.try_clone()?,
            until: head_deadline,
        });
        let Some((op, headers)) = read_head(&mut reader)? else {
            return respond(&mut stream, "400 Bad Request", b"bad request");
        };
        let len: usize = headers.get("content-length").and_then(|s| s.parse().ok()).unwrap_or(0);
        if len > MAX_FRAME {
            return respond(&mut stream, "413 Payload Too Large", b"too large");
        }
        let nonce = headers.get("x-cs-nonce").and_then(|s| proto::unhex(s)).unwrap_or_default();
        let mac = headers.get("x-cs-auth").and_then(|s| proto::unhex(s)).unwrap_or_default();
        if nonce.len() != 12
            || !self.keys.check_auth(&op, &nonce, len, &mac)
            || self.seen.lock().unwrap().contains_key(&nonce)
        {
            // Closing with unread input resets the connection, and the phone would
            // see a network error instead of "wrong token".
            let _ = std::io::copy(&mut reader.take(len.min(4096) as u64), &mut std::io::sink());
            return respond(&mut stream, "403 Forbidden", b"forbidden");
        }

        reader.get_mut().until = Instant::now() + BODY_TIMEOUT;
        let mut body = Vec::new();
        reader.take(len as u64).read_to_end(&mut body)?;
        if body.len() != len || !body.starts_with(&nonce) {
            return respond(&mut stream, "400 Bad Request", b"bad request");
        }
        let Some(frame) = self.keys.open_request(&op, body) else {
            return respond(&mut stream, "403 Forbidden", b"forbidden");
        };

        let (header, clip) = if op == "hello" {
            // Replaying a hello is harmless: the answer is bound to its nonce.
            let h = [
                ("st", "ok".to_string()),
                ("id", self.id.clone()),
                ("epoch", self.epoch.clone()),
                ("now", self.now_ms().to_string()),
                ("seq", self.state.seq().to_string()),
            ];
            (h.map(|(k, v)| (k.to_string(), v)).into(), None)
        } else if !self.is_fresh(&nonce, &frame.header) {
            (status("stale"), None)
        } else {
            match op.as_str() {
                "pull" => self.pull(&frame.header),
                "clip" => (self.receive(frame, peer), None),
                _ => (status("unknown"), None),
            }
        };
        let data = clip.as_ref().map_or(&[][..], |c| &c.data);
        let sealed = self.keys.seal_response(&op, &nonce, &header, data);
        respond(&mut stream, "200 OK", &sealed)?;
        if let Some(c) = clip {
            eprintln!("[ClipSync] Delivered {} '{}' ({} bytes) -> {peer}", c.kind, c.name, c.data.len());
        }
        Ok(())
    }

    /// Accepts each request once, and only if it was made for this run of the daemon.
    fn is_fresh(&self, nonce: &[u8], header: &Header) -> bool {
        let now = self.now_ms();
        let Some(ts) = header.get("ts").and_then(|s| s.parse::<u64>().ok()) else {
            return false;
        };
        if header.get("epoch") != Some(&self.epoch) || now.abs_diff(ts) > REPLAY_WINDOW_MS {
            return false;
        }
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|_, t| now.abs_diff(*t) <= REPLAY_WINDOW_MS);
        seen.insert(nonce.to_vec(), ts).is_none()
    }

    fn pull(&self, req: &Header) -> (Header, Option<Arc<Clip>>) {
        let since = req.get("since").and_then(|s| s.parse().ok()).unwrap_or(0);
        let Some((seq, clip)) = self.state.wait_outbound(since, PULL_WAIT) else {
            return (status("none"), None);
        };
        let mut h = status("ok");
        h.insert("seq".into(), seq.to_string());
        h.insert("type".into(), clip.kind.clone());
        h.insert("mime".into(), clip.mime.clone());
        h.insert("name".into(), clip.name.clone());
        (h, Some(clip))
    }

    fn receive(&self, frame: proto::Frame, peer: IpAddr) -> Header {
        let len = frame.data.len();
        if len == 0 || len > MAX_BYTES {
            return status("too-large");
        }
        let get = |k: &str, default: &str| frame.header.get(k).cloned().unwrap_or_else(|| default.to_string());
        let kind = get("type", "text");
        let clip = Clip {
            mime: get("mime", "application/octet-stream"),
            name: sanitize_filename(&get("name", "clip.bin")),
            hash: proto::sha256_hex(&frame.data),
            kind: kind.clone(),
            data: frame.data,
        };
        match self.state.enqueue_inbound(clip) {
            Accepted::Queued => {
                eprintln!("[ClipSync] Received {kind} ({len} bytes) from {peer}");
                status("ok")
            }
            Accepted::Duplicate => status("dup"),
            Accepted::Busy => status("busy"),
        }
    }
}

struct ConnSlot {
    srv: Arc<Server>,
    ip: IpAddr,
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        let mut conns = self.srv.conns.lock().unwrap();
        if let Some(n) = conns.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                conns.remove(&self.ip);
            }
        }
    }
}

/// Bounds the whole read, not each call, so a client cannot trickle bytes forever.
struct Deadline {
    stream: TcpStream,
    until: Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

/// Reads "POST /v2/<op>" and the headers, within a fixed size.
fn read_head(reader: &mut impl BufRead) -> std::io::Result<Option<(String, HashMap<String, String>)>> {
    let mut head = reader.take(MAX_HEAD);
    let mut line = String::new();
    head.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some("POST"), Some(path)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let Some(op) = path.strip_prefix("/v2/").map(str::to_string) else {
        return Ok(None);
    };
    let mut headers = HashMap::new();
    loop {
        line.clear();
        head.read_line(&mut line)?;
        if !line.ends_with('\n') {
            return Ok(None); // cut off, or over the limit
        }
        let text = line.trim();
        if text.is_empty() {
            return Ok(Some((op, headers)));
        }
        if let Some((k, v)) = text.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: &[u8]) -> std::io::Result<()> {
    // Built first: write! on a socket would send every piece as its own packet.
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn status(st: &str) -> Header {
    [("st".to_string(), st.to_string())].into()
}

fn subnet_broadcast() -> Option<SocketAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?; // sends nothing, only picks the route
    match sock.local_addr().ok()? {
        SocketAddr::V4(a) => {
            let [x, y, z, _] = a.ip().octets();
            Some(([x, y, z, 255], DISC_PORT).into())
        }
        SocketAddr::V6(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_is_bounded() {
        let ok = b"POST /v2/clip HTTP/1.1\r\nX-A: 1\r\n\r\n";
        let (op, h) = read_head(&mut &ok[..]).unwrap().unwrap();
        assert_eq!((op.as_str(), h["x-a"].as_str()), ("clip", "1"));
        let huge = [&b"POST /v2/clip HTTP/1.1\r\n"[..], &[b'a'; 100_000]].concat();
        assert!(read_head(&mut &huge[..]).unwrap().is_none());
        assert!(read_head(&mut &b"GET / HTTP/1.1\r\n\r\n"[..]).unwrap().is_none());
    }

    #[test]
    fn requests_are_accepted_once() {
        let s = Server::new(Keys::derive("0123456789abcdef"), "pc".into(), Arc::default());
        let h = |epoch: &str, ts: u64| -> Header {
            [("epoch".into(), epoch.into()), ("ts".into(), ts.to_string())].into()
        };
        let good = h(&s.epoch, s.now_ms());
        assert!(s.is_fresh(&[1; 12], &good));
        assert!(!s.is_fresh(&[1; 12], &good));
        assert!(!s.is_fresh(&[2; 12], &h("other", s.now_ms())));
        assert!(!s.is_fresh(&[3; 12], &h(&s.epoch, s.now_ms() + REPLAY_WINDOW_MS + 1000)));
    }
}

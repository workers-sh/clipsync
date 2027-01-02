//! Talks to other computers with the same token. Each side only asks the other for its clips,
//! through the same endpoint the phones use, so nothing has to be sent twice.

use crate::journal::say;
use crate::net::{Deadline, Identity, MAX_HEAD, Server, clip_from, read_headers};
use crate::proto::{self, Frame, Header, MAX_FRAME, NONCE_LEN};
use crate::state::Accepted;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Error, Read, Result, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const MAX_PEERS: usize = 8;
const FORGET_AFTER: Duration = Duration::from_secs(10 * 60);
/// A clip older than this is no news to a computer that has just woken up.
const MAX_AGE_MS: u64 = 5 * 60 * 1000;
/// Longer than the other side holds a request open, plus the time for a large clip.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(145);

/// The computers we ask for clips, by name.
#[derive(Default)]
pub struct Peers(Mutex<HashMap<String, Arc<Peer>>>);

struct Peer {
    id: String,
    me: Arc<Identity>,
    addr: Mutex<(SocketAddr, Instant)>,
    /// What we have already seen of its clips.
    last: Mutex<Option<Position>>,
    /// Its thread has ended; the next beacon starts anew.
    gone: AtomicBool,
}

struct Position {
    epoch: String,
    seq: u64,
}

/// One run of the other daemon: its clock, and the numbering of its clips.
struct Session {
    epoch: String,
    started: Instant,
    their_ms: u64,
}

impl Peers {
    /// Called for every beacon of another computer, which comes every few seconds.
    pub fn heard(&self, server: &Arc<Server>, me: &Arc<Identity>, id: &str, addr: SocketAddr) {
        let mut peers = self.0.lock().unwrap();
        // The rest belonged to our former token, or was switched off or renamed long ago.
        peers.retain(|_, p| Arc::ptr_eq(&p.me, me) && !p.gone.load(Ordering::Acquire));
        if let Some(peer) = peers.get(id) {
            *peer.addr.lock().unwrap() = (addr, Instant::now());
            return;
        }
        if peers.len() >= MAX_PEERS {
            return;
        }
        let peer = Arc::new(Peer {
            id: id.into(),
            me: Arc::clone(me),
            addr: Mutex::new((addr, Instant::now())),
            last: Mutex::default(),
            gone: AtomicBool::new(false),
        });
        let (server, p) = (Arc::clone(server), Arc::clone(&peer));
        if thread::Builder::new().spawn(move || p.run(&server)).is_ok() {
            peers.insert(id.into(), peer);
        }
    }
}

impl Peer {
    fn run(&self, server: &Server) {
        let mut session = None;
        let mut reported = false;
        loop {
            if !Arc::ptr_eq(&self.me, &server.identity()) {
                return;
            }
            let (addr, heard) = *self.addr.lock().unwrap();
            if session.is_none() && heard.elapsed() > FORGET_AFTER {
                self.gone.store(true, Ordering::Release);
                return;
            }
            // Switched off or gone elsewhere: keep quiet until its next beacon.
            if server.state.is_paused() || (session.is_none() && heard.elapsed() > Duration::from_secs(10)) {
                thread::sleep(Duration::from_millis(500));
                continue;
            }
            match self.step(server, addr, &mut session) {
                Ok(()) => reported = false,
                Err(e) => {
                    session = None;
                    if !reported {
                        say!("No connection to {} at {addr}: {e}", self.id);
                        reported = true;
                    }
                    thread::sleep(Duration::from_secs(3));
                }
            }
        }
    }

    /// Greets the computer if need be, then waits for one clip.
    fn step(&self, server: &Server, addr: SocketAddr, session: &mut Option<Session>) -> Result<()> {
        let s = match session {
            Some(s) => s,
            None => session.insert(self.greet(server, addr)?),
        };
        let since = self.last.lock().unwrap().as_ref().map_or(0, |p| p.seq);
        let request = [
            ("epoch", s.epoch.clone()),
            ("ts", (s.their_ms + s.started.elapsed().as_millis() as u64).to_string()),
            ("since", since.to_string()),
        ];
        let frame = self.exchange(addr, "pull", &request)?;
        server.state.journal.seen(addr.ip(), None);
        match field(&frame, "st") {
            "none" => return Ok(()),
            "stale" => {
                // It restarted, or one of us slept and the clocks went apart.
                *session = None;
                thread::sleep(Duration::from_millis(200));
                return Ok(());
            }
            "ok" => {}
            other => return Err(Error::other(format!("status '{other}'"))),
        }
        let (seq, age) = (number(&frame, "seq"), number(&frame, "age"));
        // Our token may have changed while we waited.
        if !Arc::ptr_eq(&self.me, &server.identity()) {
            return Ok(());
        }
        if age <= MAX_AGE_MS
            && let Some(clip) = clip_from(frame)
            && server.state.enqueue_inbound(Arc::new(clip), addr.ip()) == Accepted::Busy
        {
            // Paused, or too much at once: leave it unread and ask again.
            thread::sleep(Duration::from_millis(500));
            return Ok(());
        }
        if let Some(position) = self.last.lock().unwrap().as_mut() {
            position.seq = seq;
        }
        Ok(())
    }

    fn greet(&self, server: &Server, addr: SocketAddr) -> Result<Session> {
        let started = Instant::now();
        let request = [("name", self.me.id.clone()), ("kind", "computer".into())];
        let frame = self.exchange(addr, "hello", &request)?;
        if field(&frame, "id") != self.id {
            return Err(Error::other("another computer answered"));
        }
        let epoch = field(&frame, "epoch").to_string();
        let mut last = self.last.lock().unwrap();
        match last.as_mut() {
            // What was copied before we met is not news.
            None => {
                say!("Connected to {} at {addr}", self.id);
                *last = Some(Position { epoch: epoch.clone(), seq: number(&frame, "seq") });
            }
            // It restarted and counts from the beginning.
            Some(p) if p.epoch != epoch => *p = Position { epoch: epoch.clone(), seq: 0 },
            Some(_) => {}
        }
        server.state.journal.seen(addr.ip(), Some((&self.id, true)));
        Ok(Session { epoch, started, their_ms: number(&frame, "now") })
    }

    fn exchange(&self, addr: SocketAddr, op: &str, header: &[(&str, String)]) -> Result<Frame> {
        let keys = &self.me.keys;
        let nonce = proto::random::<NONCE_LEN>();
        let header: Header = header.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        let body = keys.seal_request(op, &nonce, &header);
        let head = format!(
            "POST /v2/{op} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nX-CS-Nonce: {}\r\nX-CS-Auth: {}\r\n\r\n",
            body.len(),
            proto::hex(&nonce),
            proto::hex(&keys.auth(op, &nonce, body.len()))
        );
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(4))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        stream.write_all(&[head.as_bytes(), &body].concat())?;

        let wait = if op == "pull" { ANSWER_TIMEOUT } else { Duration::from_secs(10) };
        let mut reader = BufReader::new(Deadline { stream, until: Instant::now() + wait });
        let mut limited = (&mut reader).take(MAX_HEAD);
        let mut status = String::new();
        limited.read_line(&mut status)?;
        let headers = read_headers(&mut limited)?.ok_or_else(|| Error::other("bad answer"))?;
        match status.split_whitespace().nth(1) {
            Some("200") => {}
            Some("403") => return Err(Error::other("it has another token")),
            other => return Err(Error::other(format!("HTTP {}", other.unwrap_or("?")))),
        }
        let len = headers.get("content-length").and_then(|s| s.parse().ok()).unwrap_or(0);
        if len > MAX_FRAME {
            return Err(Error::other("the answer is too large"));
        }
        let mut body = Vec::new();
        reader.take(len as u64).read_to_end(&mut body)?;
        // Only a holder of the token can answer this very request.
        keys.open_response(op, &nonce, body)
            .ok_or_else(|| Error::other("cannot verify the computer"))
    }
}

fn field<'a>(frame: &'a Frame, key: &str) -> &'a str {
    frame.header.get(key).map_or("", String::as_str)
}

fn number(frame: &Frame, key: &str) -> u64 {
    field(frame, key).parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Clip, SyncState};

    const TOKEN: &str = "0123456789abcdef";

    fn text(s: &str) -> Arc<Clip> {
        Arc::new(Clip {
            kind: "text".into(),
            mime: "text/plain".into(),
            name: "clip.txt".into(),
            hash: proto::sha256_hex(s.as_bytes()),
            data: s.into(),
            secret: true,
        })
    }

    fn wait_for(state: &SyncState, secs: u64) -> Option<String> {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if let Some(c) = state.take_inbound() {
                assert!(c.secret, "the mark of a password travels along");
                return Some(String::from_utf8(c.data.clone()).unwrap());
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    }

    #[test]
    fn computers_exchange_clips() {
        let new = |id, token| Server::new(Identity::new(token, id), Arc::new(SyncState::default()));
        let (pc, laptop) = (new("pc", TOKEN), new("laptop", TOKEN));
        pc.state.publish(text("before we met"));
        let addr = pc.serve_for_test();
        let peers = Peers::default();
        peers.heard(&laptop, &laptop.identity(), "pc", addr);
        assert_eq!(wait_for(&laptop.state, 1), None);
        pc.state.publish(text("hello"));
        assert_eq!(wait_for(&laptop.state, 5).as_deref(), Some("hello"));
        // The echo must not travel back.
        laptop.state.publish(text("hello"));
        assert_eq!(laptop.state.seq(), 0);

        laptop.state.paused.store(true, Ordering::Relaxed);
        pc.state.publish(text("during pause"));
        assert_eq!(wait_for(&laptop.state, 1), None);
        laptop.state.paused.store(false, Ordering::Relaxed);
        assert_eq!(wait_for(&laptop.state, 5).as_deref(), Some("during pause"));

        let (_, seen) = &pc.state.journal.devices()[0];
        assert_eq!((seen.name.as_str(), seen.computer), ("laptop", true));
        let stranger = new("stranger", "another-token-000");
        peers.heard(&stranger, &stranger.identity(), "pc", addr);
        pc.state.publish(text("secret"));
        assert_eq!(wait_for(&stranger.state, 1), None);

        // A clip that waits for an answer is not given out under a token that was just changed.
        peers.heard(&laptop, &laptop.identity(), "pc", addr);
        thread::sleep(Duration::from_secs(1));
        while laptop.state.take_inbound().is_some() {}
        pc.set_identity(Identity::new("fresh-token-000000", "pc"));
        pc.state.publish(text("not for you"));
        assert_eq!(wait_for(&laptop.state, 1), None);
    }
}

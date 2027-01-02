//! ClipSync protocol v2: everything on the wire is authenticated and encrypted
//! with keys derived from the shared token. The token itself is never sent.
//!
//! Must stay in step with `ClipProto.java`; both sides check the same vectors.

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const HTTP_PORT: u16 = 45891;
pub const DISC_PORT: u16 = 45890;
/// Largest clip we transfer.
pub const MAX_BYTES: usize = 25 * 1024 * 1024;
/// Room for the nonce, tag and metadata around a clip.
pub const MAX_FRAME: usize = MAX_BYTES + 16 * 1024;
pub const MIN_TOKEN_LEN: usize = 16;

const KDF_SALT: &[u8] = b"clipsync-v2";
const KDF_ROUNDS: u32 = 100_000;
pub const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MAC_LEN: usize = 32;

const MAGIC_PROBE: &[u8] = b"CS2P";
const MAGIC_REPLY: &[u8] = b"CS2R";
const MAGIC_BEACON: &[u8] = b"CS2B";
pub const DISC_NONCE_LEN: usize = 16;

type HmacSha256 = Hmac<Sha256>;
pub type Header = BTreeMap<String, String>;

pub struct Keys {
    disc: [u8; 32],
    auth: [u8; 32],
    req: Aes256Gcm,
    resp: Aes256Gcm,
}

pub struct Frame {
    pub header: Header,
    pub data: Vec<u8>,
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> HmacSha256 {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    for p in parts {
        mac.update(p);
    }
    mac
}

fn hmac32(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    hmac(key, parts).finalize().into_bytes().into()
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("system random generator");
    b
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// Why a token cannot be used, or `None` if it is fine.
pub fn token_problem(token: &str) -> Option<&'static str> {
    if token == "clipsync-local-secret" {
        return Some("this is the old public default token");
    }
    if token.len() < MIN_TOKEN_LEN {
        return Some("the token must have at least 16 characters");
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Some("the token may contain only letters, digits, '.', '_' and '-'");
    }
    None
}

impl Keys {
    pub fn derive(token: &str) -> Self {
        let mut master = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(token.as_bytes(), KDF_SALT, KDF_ROUNDS, &mut master);
        let sub = |label: &[u8]| hmac32(&master, &[label]);
        Self {
            disc: sub(b"disc"),
            auth: sub(b"auth"),
            req: Aes256Gcm::new(&sub(b"req").into()),
            resp: Aes256Gcm::new(&sub(b"resp").into()),
        }
    }

    /// Checks the cheap pre-body MAC, so strangers cannot make us buffer a clip.
    pub fn check_auth(&self, op: &str, nonce: &[u8], len: usize, mac: &[u8]) -> bool {
        hmac(&self.auth, &[op.as_bytes(), b"|", nonce, len.to_string().as_bytes()])
            .verify_slice(mac)
            .is_ok()
    }

    pub fn open_request(&self, op: &str, body: Vec<u8>) -> Option<Frame> {
        open(&self.req, format!("req|{op}").as_bytes(), body)
    }

    pub fn seal_response(&self, op: &str, req_nonce: &[u8], header: &Header, data: &[u8]) -> Vec<u8> {
        let nonce = random::<NONCE_LEN>();
        seal(&self.resp, &nonce, &resp_aad(op, req_nonce), header, data)
    }

    pub fn auth(&self, op: &str, nonce: &[u8], len: usize) -> [u8; 32] {
        hmac32(&self.auth, &[op.as_bytes(), b"|", nonce, len.to_string().as_bytes()])
    }

    pub fn seal_request(&self, op: &str, nonce: &[u8; NONCE_LEN], header: &Header) -> Vec<u8> {
        seal(&self.req, nonce, format!("req|{op}").as_bytes(), header, &[])
    }

    pub fn open_response(&self, op: &str, req_nonce: &[u8], body: Vec<u8>) -> Option<Frame> {
        open(&self.resp, &resp_aad(op, req_nonce), body)
    }

    /// Returns the port and the name from another computer's beacon.
    pub fn parse_beacon(&self, pkt: &[u8]) -> Option<(u16, String)> {
        const FIXED: usize = 4 + DISC_NONCE_LEN + 2 + 1;
        if pkt.len() < FIXED + MAC_LEN || !pkt.starts_with(MAGIC_BEACON) {
            return None;
        }
        let (body, mac) = pkt.split_at(pkt.len() - MAC_LEN);
        if body.len() != FIXED + usize::from(body[FIXED - 1]) {
            return None;
        }
        hmac(&self.disc, &[body]).verify_slice(mac).ok()?;
        let port = u16::from_be_bytes([body[FIXED - 3], body[FIXED - 2]]);
        Some((port, String::from_utf8(body[FIXED..].to_vec()).ok()?))
    }

    /// Returns the nonce of a valid phone probe.
    pub fn parse_probe(&self, pkt: &[u8]) -> Option<[u8; DISC_NONCE_LEN]> {
        if pkt.len() != 4 + DISC_NONCE_LEN + MAC_LEN || !pkt.starts_with(MAGIC_PROBE) {
            return None;
        }
        let (body, mac) = pkt.split_at(4 + DISC_NONCE_LEN);
        hmac(&self.disc, &[body]).verify_slice(mac).ok()?;
        body[4..].try_into().ok()
    }

    pub fn reply(&self, nonce: &[u8; DISC_NONCE_LEN], port: u16, id: &str) -> Vec<u8> {
        self.announce(MAGIC_REPLY, nonce, port, id)
    }

    /// Announces us. Being replayable, it proves nothing: whoever hears it must greet us first.
    pub fn beacon(&self, port: u16, id: &str) -> Vec<u8> {
        self.announce(MAGIC_BEACON, &random(), port, id)
    }

    fn announce(&self, magic: &[u8], nonce: &[u8; DISC_NONCE_LEN], port: u16, id: &str) -> Vec<u8> {
        let mut pkt = magic.to_vec();
        pkt.extend_from_slice(nonce);
        pkt.extend_from_slice(&port.to_be_bytes());
        pkt.push(id.len() as u8);
        pkt.extend_from_slice(id.as_bytes());
        let mac = hmac32(&self.disc, &[&pkt]);
        pkt.extend_from_slice(&mac);
        pkt
    }
}

fn resp_aad(op: &str, req_nonce: &[u8]) -> Vec<u8> {
    [format!("resp|{op}|").as_bytes(), req_nonce].concat()
}

/// nonce | AES-GCM( u32 header length | "k=v\n"... | data )
fn seal(key: &Aes256Gcm, nonce: &[u8; NONCE_LEN], aad: &[u8], header: &Header, data: &[u8]) -> Vec<u8> {
    let head: String = header.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let mut out = Vec::with_capacity(NONCE_LEN + 4 + head.len() + data.len() + TAG_LEN);
    out.extend_from_slice(nonce);
    out.extend_from_slice(&(head.len() as u32).to_be_bytes());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(data);
    let tag = key
        .encrypt_in_place_detached(Nonce::from_slice(nonce), aad, &mut out[NONCE_LEN..])
        .expect("clip is far below the AES-GCM limit");
    out.extend_from_slice(&tag);
    out
}

fn open(key: &Aes256Gcm, aad: &[u8], mut body: Vec<u8>) -> Option<Frame> {
    if body.len() < NONCE_LEN + 4 + TAG_LEN {
        return None;
    }
    let tag = body.split_off(body.len() - TAG_LEN);
    let (nonce, text) = body.split_at_mut(NONCE_LEN);
    key.decrypt_in_place_detached(Nonce::from_slice(nonce), aad, text, Tag::from_slice(&tag))
        .ok()?;
    let head_len = u32::from_be_bytes(text[..4].try_into().ok()?) as usize;
    let head = std::str::from_utf8(text[4..].get(..head_len)?).ok()?;
    let header = head
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    body.drain(..NONCE_LEN + 4 + head_len);
    Some(Frame { header, data: body })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn header() -> Header {
        [("name", "a.txt"), ("type", "text")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into()
    }

    /// Same expected values as in tests/ProtoTest.java.
    #[test]
    fn matches_java_vectors() {
        let k = Keys::derive(TOKEN);
        let framed = seal(&k.req, &[7; 12], b"req|clip", &header(), "привет".as_bytes());
        assert_eq!(sha256_hex(&framed), "c29938be4c5e826453ef3101fb877df87446e46af8115b185acedf2e78589f50");
        let reply = k.reply(&[9; 16], 45891, "pc");
        assert_eq!(sha256_hex(&reply), "b7c1559b97aeade015468df7fea2058e41df059d78f87edd2296baefc333dd38");
        let auth = hmac32(&k.auth, &[b"clip", b"|", &[7; 12], b"100"]);
        assert_eq!(sha256_hex(&auth), "729b558c776d4af06d7592614a4ce63bb976b110b5c386314230a4a315de96b7");
        assert!(k.check_auth("clip", &[7; 12], 100, &auth));
        assert!(!k.check_auth("clip", &[7; 12], 101, &auth));
    }

    #[test]
    fn frame_round_trip_and_tampering() {
        let k = Keys::derive(TOKEN);
        let framed = seal(&k.req, &[1; 12], b"req|clip", &header(), b"data");
        let f = k.open_request("clip", framed.clone()).unwrap();
        assert_eq!((f.header, f.data), (header(), b"data".to_vec()));
        assert!(k.open_request("pull", framed.clone()).is_none());
        let mut bad = framed.clone();
        bad[20] ^= 1;
        assert!(k.open_request("clip", bad).is_none());
        assert!(Keys::derive("another-token-000000").open_request("clip", framed).is_none());
        assert!(k.open_request("clip", vec![0; 10]).is_none());
    }

    #[test]
    fn discovery_never_contains_the_token() {
        let k = Keys::derive(TOKEN);
        for pkt in [k.beacon(1, "pc"), k.reply(&[1; 16], 1, "pc")] {
            assert!(!pkt.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
            assert!(k.parse_probe(&pkt).is_none());
        }
        let beacon = k.beacon(45891, "ноут");
        assert_eq!(k.parse_beacon(&beacon), Some((45891, "ноут".into())));
        assert!(k.parse_beacon(&k.reply(&[1; 16], 1, "pc")).is_none());
        assert!(k.parse_beacon(&beacon[..beacon.len() - 1]).is_none());
        assert!(Keys::derive("another-token-000000").parse_beacon(&beacon).is_none());
        let mut probe = b"CS2P".to_vec();
        probe.extend_from_slice(&[3; 16]);
        let mac = hmac32(&k.disc, &[&probe]);
        probe.extend_from_slice(&mac);
        assert_eq!(k.parse_probe(&probe), Some([3; 16]));
        probe[5] ^= 1;
        assert!(k.parse_probe(&probe).is_none());
    }

    #[test]
    fn token_rules() {
        assert!(token_problem("clipsync-local-secret").is_some());
        assert!(token_problem("short").is_some());
        assert!(token_problem("has spaces in it 123").is_some());
        assert!(token_problem(TOKEN).is_none());
    }
}

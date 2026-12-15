//! A small WebSocket client codec (RFC 6455), pure: the opening handshake's request and the check of its answer,
//! client frames (always masked) and an incremental reader of the server's frames. Only what Hermes' gateway needs:
//! text messages, ping / pong and close; no extensions. Not a port: the Python app has no WebSocket client.
//!
//! The bytes go over the wire in `system::hermes_link`; nothing here does I/O.

use base64::Engine;

/// The largest message (all its fragments together) the reader accepts.
pub const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// The largest handshake answer the reader accepts (status line and headers).
pub const MAX_HANDSHAKE: usize = 16 * 1024;

/// SHA-1 (FIPS 180-4), only for the handshake's `Sec-WebSocket-Accept` check (RFC 6455 4.2.2), never for security.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*c);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The `Sec-WebSocket-Accept` a server must answer to `key` (RFC 6455 4.2.2).
pub fn accept_for(key: &str) -> String {
    let mut s = key.as_bytes().to_vec();
    s.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    b64(&sha1(&s))
}

/// The `Sec-WebSocket-Key` for 16 random bytes.
pub fn key_for(nonce: [u8; 16]) -> String {
    b64(&nonce)
}

/// The opening handshake (RFC 6455 4.1): `GET path` on `authority` ("127.0.0.1:9119") with the subprotocols offered,
/// no Origin (a native client sends none) and no other header. None when a part could smuggle a header in (a CR,
/// LF or a character outside visible ASCII): the request is never built from such text.
pub fn handshake_request(authority: &str, path: &str, key: &str, protocols: &[&str]) -> Option<String> {
    let clean = |s: &str| !s.is_empty() && s.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b',');
    if !clean(authority) || !clean(path) || !clean(key) || !protocols.iter().all(|p| clean(p)) {
        return None;
    }
    // one buffer, sized up front and only appended to: a protocol may carry a secret (Hermes' ticket), and the
    // caller wipes this one copy; no temporary or reallocation leaves another behind
    let size = 160 + path.len() + authority.len() + key.len() + protocols.iter().map(|p| p.len() + 2).sum::<usize>();
    let mut r = String::with_capacity(size);
    for part in ["GET ", path, " HTTP/1.1\r\nHost: ", authority, "\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n",
                 "Sec-WebSocket-Key: ", key, "\r\nSec-WebSocket-Version: 13\r\n"] {
        r.push_str(part);
    }
    for (i, p) in protocols.iter().enumerate() {
        r.push_str(if i == 0 { "Sec-WebSocket-Protocol: " } else { ", " });
        r.push_str(p);
    }
    if !protocols.is_empty() {
        r.push_str("\r\n");
    }
    r.push_str("\r\n");
    debug_assert!(r.len() <= size);
    Some(r)
}

/// Why a handshake answer was not taken. Fixed words: the answer's own text is never repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeError {
    /// not all of the headers yet (read more)
    Incomplete,
    /// longer than MAX_HANDSHAKE
    TooLong,
    /// not "101": the server refused the upgrade (Hermes answers a bad ticket with a close or a 403)
    Refused,
    /// a 101 without the right Upgrade / Connection / Accept
    NotWebSocket,
    /// the server picked another subprotocol than the one wanted (or none)
    Protocol,
}

/// Check the server's answer to `handshake_request`: the 101, the upgrade headers, the accept value for `key` and
/// the subprotocol `want`. Ok(n): the answer ends after n bytes (any byte after it is the first frame's).
pub fn check_handshake(buf: &[u8], key: &str, want: &str) -> Result<usize, HandshakeError> {
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) else {
        return Err(if buf.len() > MAX_HANDSHAKE { HandshakeError::TooLong } else { HandshakeError::Incomplete });
    };
    if end > MAX_HANDSHAKE {
        return Err(HandshakeError::TooLong);
    }
    let text = String::from_utf8_lossy(&buf[..end]);
    let mut lines = text.split("\r\n");
    let status = lines.next().unwrap_or("");
    let mut parts = status.split(' ');
    if !parts.next().is_some_and(|v| v.starts_with("HTTP/1.")) || parts.next() != Some("101") {
        return Err(HandshakeError::Refused);
    }
    let mut upgrade = false;
    let mut connection = false;
    let mut accept = false;
    let mut protocol: Option<String> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        match name.as_str() {
            "upgrade" => upgrade = value.eq_ignore_ascii_case("websocket"),
            "connection" => connection = value.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")),
            "sec-websocket-accept" => accept = value == accept_for(key),
            "sec-websocket-protocol" => protocol = Some(value.to_string()),
            _ => {}
        }
    }
    if !(upgrade && connection && accept) {
        return Err(HandshakeError::NotWebSocket);
    }
    if protocol.as_deref() != Some(want) {
        return Err(HandshakeError::Protocol);
    }
    Ok(end)
}

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

/// One client frame, final, masked with `mask` (a client must mask every frame, RFC 6455 5.3).
pub fn client_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0F));
    let n = payload.len();
    if n < 126 {
        out.push(0x80 | n as u8);
    } else if n <= 0xFFFF {
        out.push(0x80 | 126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// What the server sent, one message at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// a whole text message (fragments joined)
    Text(String),
    /// a ping: answer with a pong carrying the same bytes
    Ping(Vec<u8>),
    /// a pong (nothing to do)
    Pong,
    /// the server closes (its status code, when it sent one)
    Close(Option<u16>),
    /// a binary message (Hermes sends none; skipped)
    Binary,
}

/// Why the server's bytes cannot be read on: the connection is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// a server frame was masked, used a reserved bit or opcode, or a control frame was long or fragmented
    Protocol,
    /// a message past MAX_MESSAGE
    TooLong,
    /// a text message that is not UTF-8
    NotText,
}

/// The server's frames, read as the bytes come in: `push` what was read, then take messages with `next_message`
/// until None.
#[derive(Debug, Default)]
pub struct Reader {
    buf: Vec<u8>,
    /// a fragmented message so far: its opcode and bytes
    partial: Option<(u8, Vec<u8>)>,
}

impl Reader {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes waiting (read, not yet a whole frame).
    pub fn pending(&self) -> usize {
        self.buf.len() + self.partial.as_ref().map_or(0, |p| p.1.len())
    }

    /// Give the buffer's spare room back once it is empty (a large answer leaves a large buffer behind).
    pub fn shrink(&mut self) {
        if self.buf.is_empty() {
            self.buf = Vec::new();
        }
    }

    /// The next whole message, None when more bytes are needed.
    pub fn next_message(&mut self) -> Result<Option<Incoming>, FrameError> {
        loop {
            let b = &self.buf;
            if b.len() < 2 {
                return Ok(None);
            }
            let (fin, rsv, op) = (b[0] & 0x80 != 0, b[0] & 0x70, b[0] & 0x0F);
            if b[1] & 0x80 != 0 || rsv != 0 {
                return Err(FrameError::Protocol);
            }
            let (len, head) = match b[1] & 0x7F {
                126 if b.len() >= 4 => (u64::from(u16::from_be_bytes([b[2], b[3]])), 4),
                127 if b.len() >= 10 => (u64::from_be_bytes(b[2..10].try_into().expect("8 bytes")), 10),
                126 | 127 => return Ok(None),
                n => (u64::from(n), 2),
            };
            let control = op >= 0x8;
            if control && (len > 125 || !fin) {
                return Err(FrameError::Protocol);
            }
            let so_far = self.partial.as_ref().map_or(0, |p| p.1.len()) as u64;
            if len > MAX_MESSAGE as u64 || (!control && so_far + len > MAX_MESSAGE as u64) {
                return Err(FrameError::TooLong);
            }
            let len = len as usize;
            if b.len() < head + len {
                return Ok(None);
            }
            let payload: Vec<u8> = self.buf[head..head + len].to_vec();
            self.buf.drain(..head + len);
            match op {
                OP_PING => return Ok(Some(Incoming::Ping(payload))),
                OP_PONG => return Ok(Some(Incoming::Pong)),
                OP_CLOSE => {
                    let code = (payload.len() >= 2).then(|| u16::from_be_bytes([payload[0], payload[1]]));
                    return Ok(Some(Incoming::Close(code)));
                }
                OP_TEXT | OP_BINARY => {
                    if self.partial.is_some() {
                        return Err(FrameError::Protocol); // a new message before the last one ended
                    }
                    if !fin {
                        self.partial = Some((op, payload));
                        continue;
                    }
                    return finish(op, payload).map(Some);
                }
                OP_CONT => {
                    let Some((first, mut so_far)) = self.partial.take() else { return Err(FrameError::Protocol) };
                    so_far.extend_from_slice(&payload);
                    if !fin {
                        self.partial = Some((first, so_far));
                        continue;
                    }
                    return finish(first, so_far).map(Some);
                }
                _ => return Err(FrameError::Protocol),
            }
        }
    }
}

fn finish(op: u8, payload: Vec<u8>) -> Result<Incoming, FrameError> {
    if op == OP_BINARY {
        return Ok(Incoming::Binary);
    }
    String::from_utf8(payload).map(Incoming::Text).map_err(|_| FrameError::NotText)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha1_known_answers() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(hex(&sha1(long)), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        assert_eq!(hex(&sha1(&[b'a'; 1000])), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }

    #[test]
    fn accept_value_of_rfc_example() {
        // RFC 6455 1.3
        assert_eq!(accept_for("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!(key_for(*b"the sample nonce"), "dGhlIHNhbXBsZSBub25jZQ==");
    }

    #[test]
    fn request_has_the_headers_and_refuses_injection() {
        let r = handshake_request("127.0.0.1:9119", "/api/ws", "k==", &["hermes-gateway-v1", "t.abc"]).unwrap();
        assert!(r.starts_with("GET /api/ws HTTP/1.1\r\nHost: 127.0.0.1:9119\r\n"));
        assert!(r.contains("Sec-WebSocket-Protocol: hermes-gateway-v1, t.abc\r\n"));
        assert!(r.ends_with("\r\n\r\n"));
        let protocols = "hermes-gateway-v1".len() + 2 + "t.abc".len() + 2;
        let sized = 160 + "/api/ws".len() + "127.0.0.1:9119".len() + "k==".len() + protocols;
        assert_eq!(r.capacity(), sized, "built in the one buffer sized up front (never grown)");
        assert!(!r.to_ascii_lowercase().contains("origin"));
        for bad in ["a\r\nX-Evil: 1", "a b", "a,b", ""] {
            assert!(handshake_request("127.0.0.1:1", "/", "k", &[bad]).is_none(), "{bad:?}");
            assert!(handshake_request(bad, "/", "k", &[]).is_none(), "{bad:?}");
        }
    }

    fn answer(status: &str, accept: &str, proto: Option<&str>) -> Vec<u8> {
        let mut s =
            format!("{status}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n");
        if let Some(p) = proto {
            s += &format!("Sec-WebSocket-Protocol: {p}\r\n");
        }
        s += "\r\n";
        s.into_bytes()
    }

    #[test]
    fn handshake_answer_is_checked() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let ok = accept_for(key);
        let mut good = answer("HTTP/1.1 101 Switching Protocols", &ok, Some("hermes-gateway-v1"));
        let n = good.len();
        good.extend_from_slice(&[0x81, 0x00]);
        assert_eq!(check_handshake(&good, key, "hermes-gateway-v1"), Ok(n));
        assert_eq!(check_handshake(&good[..n - 2], key, "hermes-gateway-v1"), Err(HandshakeError::Incomplete));
        let refused = answer("HTTP/1.1 403 Forbidden", &ok, None);
        assert_eq!(check_handshake(&refused, key, "hermes-gateway-v1"), Err(HandshakeError::Refused));
        let wrong = answer("HTTP/1.1 101 Switching Protocols", "AAAA", Some("hermes-gateway-v1"));
        assert_eq!(check_handshake(&wrong, key, "hermes-gateway-v1"), Err(HandshakeError::NotWebSocket));
        let other = answer("HTTP/1.1 101 Switching Protocols", &ok, Some("other"));
        assert_eq!(check_handshake(&other, key, "hermes-gateway-v1"), Err(HandshakeError::Protocol));
        let none = answer("HTTP/1.1 101 Switching Protocols", &ok, None);
        assert_eq!(check_handshake(&none, key, "hermes-gateway-v1"), Err(HandshakeError::Protocol));
        let huge = vec![b'x'; MAX_HANDSHAKE + 1];
        assert_eq!(check_handshake(&huge, key, "p"), Err(HandshakeError::TooLong));
    }

    /// A server frame (unmasked).
    fn sframe(fin: bool, op: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![if fin { 0x80 } else { 0 } | op];
        let n = payload.len();
        if n < 126 {
            out.push(n as u8);
        } else if n <= 0xFFFF {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn client_frames_are_masked() {
        let f = client_frame(OP_TEXT, b"Hello", [0x37, 0xfa, 0x21, 0x3d]);
        // RFC 6455 5.7: a masked "Hello"
        assert_eq!(f, [0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58]);
        let big = client_frame(OP_TEXT, &[0u8; 300], [1, 2, 3, 4]);
        assert_eq!(&big[..4], &[0x81, 0x80 | 126, 0x01, 0x2c]);
        assert_eq!(big.len(), 4 + 4 + 300);
        let huge = client_frame(OP_TEXT, &vec![0u8; 70_000], [0; 4]);
        assert_eq!(huge[1], 0x80 | 127);
    }

    #[test]
    fn reader_takes_split_fragmented_and_control_frames() {
        let mut r = Reader::default();
        let mut bytes = sframe(false, OP_TEXT, b"{\"a\":");
        bytes.extend(sframe(true, OP_PING, b"hi")); // a control frame between fragments
        bytes.extend(sframe(true, OP_CONT, b"1}"));
        bytes.extend(sframe(true, OP_TEXT, &vec![b'x'; 70_000]));
        bytes.extend(sframe(true, OP_CLOSE, &[0x03, 0xF5]));
        // one byte at a time: nothing is lost across reads
        let mut got = Vec::new();
        for b in &bytes {
            r.push(&[*b]);
            while let Some(m) = r.next_message().unwrap() {
                got.push(m);
            }
        }
        assert_eq!(got[0], Incoming::Ping(b"hi".to_vec()));
        assert_eq!(got[1], Incoming::Text("{\"a\":1}".into()));
        assert!(matches!(&got[2], Incoming::Text(t) if t.len() == 70_000));
        assert_eq!(got[3], Incoming::Close(Some(1013)));
        assert_eq!(r.pending(), 0);
    }

    #[test]
    fn reader_refuses_bad_frames() {
        let next = |bytes: Vec<u8>| {
            let mut r = Reader::default();
            r.push(&bytes);
            r.next_message()
        };
        // a masked server frame
        assert_eq!(next(vec![0x81, 0x81, 0, 0, 0, 0, b'a']), Err(FrameError::Protocol));
        // a reserved bit
        assert_eq!(next(vec![0xC1, 0x00]), Err(FrameError::Protocol));
        // a continuation with nothing to continue
        assert_eq!(next(sframe(true, OP_CONT, b"x")), Err(FrameError::Protocol));
        // a fragmented ping, a long ping
        assert_eq!(next(sframe(false, OP_PING, b"x")), Err(FrameError::Protocol));
        assert_eq!(next(sframe(true, OP_PING, &[0; 126])), Err(FrameError::Protocol));
        // past the size limit, judged from the header alone
        let mut head = vec![0x81, 127];
        head.extend_from_slice(&((MAX_MESSAGE as u64) + 1).to_be_bytes());
        assert_eq!(next(head), Err(FrameError::TooLong));
        // not UTF-8
        assert_eq!(next(sframe(true, OP_TEXT, &[0xff, 0xfe])), Err(FrameError::NotText));
        // a binary message is read and skipped
        assert_eq!(next(sframe(true, OP_BINARY, b"\x00")), Ok(Some(Incoming::Binary)));
    }
}

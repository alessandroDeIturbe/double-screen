//! Encrypted TCP transport: Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s, PSK derived from PIN.
//! Sits between `proto::Msg` and the socket on both sides. Wire format: each Noise record is sent as
//! u16 BE length + ciphertext (so <= 65535); a message is u32 BE length + postcard bytes, cut into
//! CHUNK-sized records. `Tx` is shared by host threads behind a Mutex; `Rx` is used by one client thread.
use crate::proto::Msg;
use anyhow::{Context, Result, bail, ensure};
use blake2::{Blake2s256, Digest};
use snow::{Builder, StatelessTransportState};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

/// Upper bound on one message (16 MiB): rejects absurd lengths before allocating.
const MAX_MSG: usize = 16 << 20;
/// Max plaintext per record, so ciphertext + tag fits the u16 length prefix.
const CHUNK: usize = 65519; // Noise limit 65535 minus 16-byte tag
/// Max wait for each handshake read.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Noise pattern: no static keys, authenticated only by the PIN-derived PSK.
const PARAMS: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";

/// Handshaken connection; `split` it into send and receive halves.
pub struct Conn(TcpStream, Arc<StatelessTransportState>);
/// Send half: stream, shared cipher state, record nonce counter.
pub struct Tx(TcpStream, Arc<StatelessTransportState>, u64);
/// Receive half: stream, shared cipher state, record nonce counter (must match the peer's send order).
pub struct Rx(TcpStream, Arc<StatelessTransportState>, u64);

// ponytail: single salted hash; a 6-digit PIN is brute-forceable offline from a sniffed
// handshake. Swap in argon2/scrypt if the LAN is hostile.
/// PIN -> 32-byte PSK. Both sides must derive the same key or the handshake fails.
fn psk(pin: &str) -> [u8; 32] {
    Blake2s256::new().chain_update(b"double-screen/v1/psk").chain_update(pin.as_bytes()).finalize().into()
}

/// Writes one length-prefixed record (u16 BE length + bytes).
fn put(s: &mut TcpStream, b: &[u8]) -> Result<()> {
    // one write: with TCP_NODELAY, separate length+body writes become two packets
    let mut v = Vec::with_capacity(b.len() + 2);
    v.extend_from_slice(&(b.len() as u16).to_be_bytes());
    v.extend_from_slice(b);
    Ok(s.write_all(&v)?)
}

/// Reads one length-prefixed record.
fn get(s: &mut TcpStream) -> Result<Vec<u8>> {
    let mut l = [0; 2];
    s.read_exact(&mut l)?;
    let mut b = vec![0; u16::from_be_bytes(l) as usize];
    s.read_exact(&mut b)?;
    Ok(b)
}

/// Two-message NN handshake; `init` = client side. A wrong PIN is detected by the responder.
pub fn handshake(mut s: TcpStream, pin: &str, init: bool) -> Result<Conn> {
    s.set_nodelay(true)?;
    // a silent peer must not hang the handshake (host stuck on a mute client, client on a busy host)
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let k = psk(pin);
    let b = Builder::new(PARAMS.parse()?).psk(0, &k)?;
    let mut buf = [0; 1024];
    let mut hs = if init { b.build_initiator()? } else { b.build_responder()? };
    if init {
        let n = hs.write_message(&[], &mut buf)?;
        put(&mut s, &buf[..n])?;
        hs.read_message(&get(&mut s)?, &mut buf)?;
    } else {
        hs.read_message(&get(&mut s)?, &mut buf)?; // wrong PIN fails here
        let n = hs.write_message(&[], &mut buf)?;
        put(&mut s, &buf[..n])?;
    }
    s.set_read_timeout(None)?;
    // stateless mode: explicit nonces let Tx and Rx share the state from different threads
    Ok(Conn(s, Arc::new(hs.into_stateless_transport_mode()?)))
}

/// Host side: accepts exactly one connection on `l`, then handshakes (blocks until a client arrives).
/// Returns the peer address too, so the host can say who is connected.
pub fn listen(l: &TcpListener, pin: &str) -> Result<(Conn, SocketAddr)> {
    let (s, peer) = l.accept()?;
    Ok((handshake(s, pin, false)?, peer))
}

/// Client side, step 1: opens the TCP connection, giving up after 5 s. Step 2 is `handshake(.., true)`;
/// kept apart so an unreachable host can be told from a wrong PIN.
pub fn dial(addr: &str) -> Result<TcpStream> {
    let a = addr.to_socket_addrs()?.next().context("indirizzo non valido")?;
    Ok(TcpStream::connect_timeout(&a, Duration::from_secs(5))?)
}


impl Conn {
    /// Splits into independent halves; the socket is cloned so each direction has its own handle.
    pub fn try_split(self) -> Result<(Tx, Rx)> {
        let r = self.0.try_clone()?;
        Ok((Tx(self.0, self.1.clone(), 0), Rx(r, self.1, 0)))
    }

    /// Infallible wrapper kept for existing callers; prefer `try_split`.
    pub fn split(self) -> (Tx, Rx) {
        self.try_split().expect("tcp clone")
    }
}

impl Tx {
    /// Socket handle for closing the connection from another thread: `shutdown` unblocks a send stuck on a
    /// full socket and ends every clone of the stream, so the peer sees the end.
    pub fn closer(&self) -> Result<TcpStream> {
        Ok(self.0.try_clone()?)
    }

    /// Stream = u32 BE length + postcard bytes, cut into encrypted records.
    pub fn send(&mut self, m: &Msg) -> Result<()> {
        let body = postcard::to_allocvec(m)?;
        ensure!(body.len() <= MAX_MSG, "message too big: {}", body.len());
        let mut plain = (body.len() as u32).to_be_bytes().to_vec();
        plain.extend(body);
        let mut out = vec![0; CHUNK + 16];
        for c in plain.chunks(CHUNK) {
            let n = self.1.write_message(self.2, c, &mut out)?;
            self.2 += 1;
            put(&mut self.0, &out[..n])?;
        }
        Ok(())
    }
}

impl Rx {
    /// Read timeout for `recv` (None = block forever), so a vanished host surfaces as an error.
    /// The socket option is shared with the Tx clone, but sends are unaffected by read timeouts.
    pub fn set_timeout(&self, t: Option<Duration>) -> Result<()> {
        Ok(self.0.set_read_timeout(t)?)
    }

    /// Reassembles one message from records; errors on oversize, bad decryption or trailing bytes.
    pub fn recv(&mut self) -> Result<Msg> {
        let mut plain = Vec::new();
        let mut out = vec![0; CHUNK + 16];
        let mut want = None;
        loop {
            let n = self.1.read_message(self.2, &get(&mut self.0)?, &mut out)?;
            self.2 += 1;
            plain.extend_from_slice(&out[..n]);
            if want.is_none() && plain.len() >= 4 {
                let l = u32::from_be_bytes(plain[..4].try_into()?) as usize;
                if l > MAX_MSG {
                    bail!("message too big: {l}");
                }
                want = Some(l + 4);
            }
            match want {
                Some(w) if plain.len() == w => return Ok(postcard::from_bytes(&plain[4..])?),
                Some(w) if plain.len() > w => bail!("trailing bytes in record"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // Multi-record message roundtrip both ways, and a wrong PIN must fail the handshake on both sides.
    fn roundtrip_and_bad_pin() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let addr = format!("127.0.0.1:{port}");
        // bind before connecting: no sleep needed, the backlog holds the connection
        let l = TcpListener::bind(&addr).unwrap();
        let h = std::thread::spawn(move || listen(&l, "1234").map(|c| c.0));
        let c = handshake(dial(&addr).unwrap(), "1234", true).unwrap();
        let (mut stx, mut srx) = c.split();
        let (mut ltx, mut lrx) = h.join().unwrap().unwrap().split();
        let m = Msg::Frame { w: 1, h: 2, keyframe: true, data: (0..300_000).map(|i| i as u8).collect() };
        // send on its own thread: 300 KB exceeds the Windows loopback buffer, so a same-thread send would block
        let m2 = m.clone();
        let w = std::thread::spawn(move || {
            stx.send(&m2).unwrap();
            stx
        });
        assert_eq!(lrx.recv().unwrap(), m);
        let _stx = w.join().unwrap();
        ltx.send(&Msg::Cursor(Some((0.5, 0.5)))).unwrap();
        assert_eq!(srx.recv().unwrap(), Msg::Cursor(Some((0.5, 0.5))));

        let l = TcpListener::bind(&addr).unwrap();
        let h = std::thread::spawn(move || listen(&l, "1234").map(|c| c.0));
        assert!(handshake(dial(&addr).unwrap(), "9999", true).is_err());
        assert!(h.join().unwrap().is_err());
    }

    #[test]
    // A peer that connects but never speaks must make the handshake fail with a timeout, not hang.
    fn silent_peer_times_out() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let _silent = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let t = std::time::Instant::now();
        assert!(listen(&l, "1234").is_err());
        assert!(t.elapsed() < Duration::from_secs(10));
    }
}

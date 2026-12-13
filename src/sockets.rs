//! Socket primitives of `std.net` for the interpreter (D281): DNS lookups and
//! TCP client streams. Under `writ run` they use the OS (`getaddrinfo` through
//! `ToSocketAddrs`, `std::net::TcpStream`); in tests, scripted peers and
//! stubbed names. The C runtime (`runtime.c`, section "sockets") does the
//! same, so interpreted and compiled programs behave alike. Protocol logic
//! (buffered reads, WebSocket) is Writ code on top of these.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// What a primitive reports, as `std.net::Raw`: `code` 0 done, 1 timed out,
/// 2 failed (with `message`), 3 closed; `id` a connection number; `bytes`
/// received, sent or the addresses found.
#[derive(Debug, Default, PartialEq)]
pub struct Raw {
    pub code: i128,
    pub id: i128,
    pub bytes: Vec<u8>,
    pub message: String,
}

impl Raw {
    fn done(id: i128, bytes: Vec<u8>) -> Raw {
        Raw {
            id,
            bytes,
            ..Raw::default()
        }
    }

    fn failed(message: String) -> Raw {
        Raw {
            code: 2,
            message,
            ..Raw::default()
        }
    }

    fn code(code: i128) -> Raw {
        Raw {
            code,
            ..Raw::default()
        }
    }
}

/// A scripted peer of the test fake: what it sends, and what it received.
#[derive(Default)]
struct Peer {
    incoming: Vec<u8>,
    at: usize,
    sent: Vec<u8>,
    open: bool,
}

/// Open streams under `writ run`, or the fake's peers and names in tests.
#[derive(Default)]
pub struct Sockets {
    streams: HashMap<i128, TcpStream>,
    next: i128,
    /// Tests: peers not yet connected to, in order, by `(host, port)`.
    scripts: Vec<(String, i128, Vec<u8>)>,
    peers: HashMap<i128, Peer>,
    names: Vec<(String, Vec<u8>)>,
}

/// Addresses as `std.net` decodes them: a length byte (4 or 16), then the
/// address, most significant byte first.
fn encode(addresses: impl Iterator<Item = IpAddr>) -> Vec<u8> {
    let mut seen: Vec<IpAddr> = Vec::new();
    let mut out = Vec::new();
    for a in addresses {
        if seen.contains(&a) {
            continue;
        }
        seen.push(a);
        match a {
            IpAddr::V4(v4) => {
                out.push(4);
                out.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                out.push(16);
                out.extend_from_slice(&v6.octets());
            }
        }
    }
    out
}

fn timed_out(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

fn failure(e: &std::io::Error) -> Raw {
    if timed_out(e) {
        Raw::code(1)
    } else {
        Raw::failed(e.to_string())
    }
}

fn millis(ms: i128) -> Duration {
    Duration::from_millis(u64::try_from(ms.max(1)).unwrap_or(u64::MAX))
}

impl Sockets {
    /// The addresses of `host`.
    pub fn lookup(&self, host: &str, real: bool) -> Raw {
        if !real {
            return match self.names.iter().find(|(h, _)| h == host) {
                Some((_, found)) => Raw::done(0, found.clone()),
                None => Raw::failed(format!("no address stubbed for {host}")),
            };
        }
        match (host, 0).to_socket_addrs() {
            Ok(addrs) => Raw::done(0, encode(addrs.map(|a| a.ip()))),
            Err(e) => Raw::failed(e.to_string()),
        }
    }

    /// A connection to `host:port` within `ms`: its number.
    pub fn open(&mut self, host: &str, port: i128, ms: i128, real: bool) -> Raw {
        if !real {
            let Some(at) = self
                .scripts
                .iter()
                .position(|(h, p, _)| h == host && *p == port)
            else {
                return Raw::failed(format!("no peer scripted for {host} port {port}"));
            };
            let (_, _, incoming) = self.scripts.remove(at);
            self.next += 1;
            let peer = Peer {
                incoming,
                open: true,
                ..Peer::default()
            };
            self.peers.insert(self.next, peer);
            return Raw::done(self.next, Vec::new());
        }
        let deadline = Instant::now() + millis(ms);
        let Ok(port) = u16::try_from(port) else {
            return Raw::failed(format!("invalid port {port}"));
        };
        let addrs = match (host, port).to_socket_addrs() {
            Ok(a) => a,
            Err(e) => return Raw::failed(e.to_string()),
        };
        let mut last = Raw::failed(format!("no addresses found for {host}"));
        for addr in addrs {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Raw::code(1);
            }
            match TcpStream::connect_timeout(&addr, left) {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    self.next += 1;
                    self.streams.insert(self.next, stream);
                    return Raw::done(self.next, Vec::new());
                }
                Err(e) => last = failure(&e),
            }
        }
        last
    }

    /// Sends all of `bytes` on connection `id`.
    pub fn transmit(&mut self, id: i128, bytes: &[u8], ms: i128) -> Raw {
        if let Some(peer) = self.peers.get_mut(&id) {
            if !peer.open {
                return Raw::code(3);
            }
            peer.sent.extend_from_slice(bytes);
            return Raw::code(0);
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Raw::code(3);
        };
        let _ = stream.set_write_timeout(Some(millis(ms)));
        match stream.write_all(bytes) {
            Ok(()) => Raw::code(0),
            Err(e) => failure(&e),
        }
    }

    /// Up to `max` bytes from connection `id`, waiting at most `ms`.
    pub fn take(&mut self, id: i128, max: i128, ms: i128) -> Raw {
        let max = usize::try_from(max.clamp(1, 1 << 20)).unwrap_or(1);
        if let Some(peer) = self.peers.get_mut(&id) {
            if !peer.open || peer.at == peer.incoming.len() {
                return Raw::code(3);
            }
            let end = (peer.at + max).min(peer.incoming.len());
            let got = peer.incoming[peer.at..end].to_vec();
            peer.at = end;
            return Raw::done(id, got);
        }
        let Some(stream) = self.streams.get_mut(&id) else {
            return Raw::code(3);
        };
        let _ = stream.set_read_timeout(Some(millis(ms)));
        let mut buf = vec![0u8; max];
        match stream.read(&mut buf) {
            Ok(0) => Raw::code(3),
            Ok(n) => {
                buf.truncate(n);
                Raw::done(id, buf)
            }
            Err(e) => failure(&e),
        }
    }

    /// Closes connection `id`; a closed or unknown one is left as it is.
    pub fn shut(&mut self, id: i128) {
        if let Some(peer) = self.peers.get_mut(&id) {
            peer.open = false;
        }
        self.streams.remove(&id);
    }

    /// Tests: the next connection to `host:port` receives `incoming`.
    pub fn script(&mut self, host: &str, port: i128, incoming: &[u8]) {
        self.scripts
            .push((host.to_string(), port, incoming.to_vec()));
    }

    /// Tests: what was sent on connection `id`.
    pub fn sent(&self, id: i128) -> Raw {
        let sent = self.peers.get(&id).map(|p| p.sent.clone());
        Raw::done(id, sent.unwrap_or_default())
    }

    /// Tests: `host` resolves to `found` (encoded as `lookup` returns it).
    pub fn stub_lookup(&mut self, host: &str, found: &[u8]) {
        self.names.retain(|(h, _)| h != host);
        self.names.push((host.to_string(), found.to_vec()));
    }
}

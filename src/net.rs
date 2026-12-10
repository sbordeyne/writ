//! A small HTTP/1.1 client for `Net` under `writ run`: plain `http://` URLs,
//! one request per connection, bodies sized by `Content-Length`, chunked, or
//! read to the end. The whole request shares one deadline. `https://` needs
//! TLS, which comes with the standard library written in Writ (D101).

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Why a request failed, as `Net.Error` tells it.
#[derive(Debug, PartialEq)]
pub enum NetError {
    Timeout,
    Unreachable(String),
    InvalidUrl,
}

/// A response: its status and its body as text.
#[derive(Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

struct Url<'u> {
    /// `host[:port]`, for the `Host` header.
    authority: &'u str,
    host: &'u str,
    port: u16,
    target: &'u str,
}

fn parse_url(url: &str) -> Result<Url<'_>, NetError> {
    if url.starts_with("https://") {
        let message = "https:// needs TLS, which `writ run` does not have yet".to_string();
        return Err(NetError::Unreachable(message));
    }
    let rest = url.strip_prefix("http://").ok_or(NetError::InvalidUrl)?;
    let (authority, target) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let target = target.split('#').next().unwrap_or("/");
    // An IPv6 host is bracketed: `[::1]:8080`.
    let split = match authority.strip_prefix('[') {
        Some(rest) => {
            let end = rest.find(']').ok_or(NetError::InvalidUrl)? + 2;
            (&authority[..end], authority[end..].strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        },
    };
    let (host, port) = match split {
        (h, Some(p)) => (h, p.parse().map_err(|_| NetError::InvalidUrl)?),
        (h, None) => (h, 80),
    };
    if host.is_empty() || host.contains(['@', ' ']) {
        return Err(NetError::InvalidUrl);
    }
    let target = if target.starts_with('?') { "/" } else { target };
    let target = if target.is_empty() { "/" } else { target };
    Ok(Url {
        authority,
        host,
        port,
        target,
    })
}

/// Sends `method` to `url` with an optional text body, waiting at most
/// `timeout` in all.
pub fn request(
    method: &str,
    url: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, NetError> {
    let parsed = parse_url(url)?;
    let deadline = Instant::now() + timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    let unreachable = |e: std::io::Error| match e.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => NetError::Timeout,
        _ => NetError::Unreachable(e.to_string()),
    };
    let host = parsed.host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<_> = (host, parsed.port)
        .to_socket_addrs()
        .map_err(unreachable)?
        .collect();
    let mut last = NetError::Unreachable(format!("no address for {host}"));
    let mut stream = None;
    for addr in addrs {
        if left().is_zero() {
            return Err(NetError::Timeout);
        }
        match TcpStream::connect_timeout(&addr, left()) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = unreachable(e),
        }
    }
    let mut stream = stream.ok_or(last)?;
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: writ\r\nAccept: */*\r\nConnection: close\r\n",
        parsed.target, parsed.authority
    );
    if let Some(b) = body {
        head.push_str("Content-Type: text/plain; charset=utf-8\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    head.push_str(body.unwrap_or(""));
    stream
        .set_write_timeout(Some(left().max(Duration::from_millis(1))))
        .map_err(unreachable)?;
    stream.write_all(head.as_bytes()).map_err(unreachable)?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let next_line = |reader: &mut BufReader<TcpStream>, line: &mut String| {
        if left().is_zero() {
            return Err(NetError::Timeout);
        }
        reader
            .get_ref()
            .set_read_timeout(Some(left()))
            .map_err(unreachable)?;
        line.clear();
        reader.read_line(line).map_err(unreachable)
    };
    next_line(&mut reader, &mut line)?;
    let status: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .filter(|s| (100..600).contains(s))
        .ok_or_else(|| NetError::Unreachable(format!("not an HTTP response: {}", line.trim())))?;
    let (mut length, mut chunked) = (None, false);
    loop {
        if next_line(&mut reader, &mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
            if name == "content-length" {
                length = value.parse::<usize>().ok();
            } else if name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked") {
                chunked = true;
            }
        }
    }
    let mut bytes = Vec::new();
    let read_exact = |reader: &mut BufReader<TcpStream>, n: usize, out: &mut Vec<u8>| {
        reader
            .get_ref()
            .set_read_timeout(Some(left().max(Duration::from_millis(1))))
            .map_err(unreachable)?;
        let mut part = vec![0; n];
        reader.read_exact(&mut part).map_err(unreachable)?;
        out.extend(part);
        Ok::<(), NetError>(())
    };
    if chunked {
        loop {
            next_line(&mut reader, &mut line)?;
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|_| NetError::Unreachable("a broken chunked body".to_string()))?;
            if size == 0 {
                break;
            }
            read_exact(&mut reader, size, &mut bytes)?;
            next_line(&mut reader, &mut line)?;
        }
    } else if let Some(n) = length {
        read_exact(&mut reader, n, &mut bytes)?;
    } else {
        reader
            .get_ref()
            .set_read_timeout(Some(left().max(Duration::from_millis(1))))
            .map_err(unreachable)?;
        reader.read_to_end(&mut bytes).map_err(unreachable)?;
    }
    Ok(Response {
        status,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_split_or_refused() {
        let u = parse_url("http://example.com:8080/a/b?x=1#frag").unwrap();
        assert_eq!(
            (u.host, u.port, u.target),
            ("example.com", 8080, "/a/b?x=1")
        );
        let u = parse_url("http://example.com").unwrap();
        assert_eq!((u.host, u.port, u.target), ("example.com", 80, "/"));
        let u = parse_url("http://[::1]:9/").unwrap();
        assert_eq!((u.host, u.port), ("[::1]", 9));
        let u = parse_url("http://[::1]/x").unwrap();
        assert_eq!((u.host, u.port, u.target), ("[::1]", 80, "/x"));
        assert_eq!(parse_url("ftp://x").err(), Some(NetError::InvalidUrl));
        assert_eq!(parse_url("http://:80/").err(), Some(NetError::InvalidUrl));
        assert_eq!(
            parse_url("http://h:port/").err(),
            Some(NetError::InvalidUrl)
        );
        assert!(matches!(
            parse_url("https://example.com"),
            Err(NetError::Unreachable(_))
        ));
    }
}

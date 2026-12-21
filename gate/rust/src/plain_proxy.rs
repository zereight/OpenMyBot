use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use ureq::Body;
use ureq::http::{HeaderName, HeaderValue, Response};

/// An HTTP proxy a plain `http:` request is handed to whole, as curl does: the request line names the full address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlainProxy {
    host: String,
    port: u16,
    authorization: Option<String>,
}

fn percent_decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok());
        match hex
            .filter(|_| bytes[at] == b'%')
            .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk
            .iter()
            .fold(0u32, |word, byte| word << 8 | u32::from(*byte))
            << (8 * (3 - chunk.len()));
        for place in 0..4 {
            if place <= chunk.len() {
                out.push(ALPHABET[(word >> (18 - 6 * place) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

impl PlainProxy {
    /// The proxy at an `http://[user[:password]@]host[:port]` address.
    pub fn parse(address: &str) -> Option<Self> {
        let after = address
            .get(..7)
            .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
            .map(|_| &address[7..])?;
        let authority = &after[..after.find(['/', '?', '#']).unwrap_or(after.len())];
        let (credentials, location) = match authority.rsplit_once('@') {
            Some((credentials, location)) => (Some(credentials), location),
            None => (None, authority),
        };
        let (host, port) = match location.strip_prefix('[') {
            Some(rest) => {
                let (host, port) = rest.split_once(']')?;
                (host, port.strip_prefix(':'))
            }
            None => match location.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (location, None),
            },
        };
        if host.is_empty() {
            return None;
        }
        let authorization = credentials
            .filter(|credentials| !credentials.split(':').next().unwrap_or("").is_empty())
            .map(|credentials| {
                let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
                let mut pair = percent_decoded(user);
                pair.push(b':');
                pair.extend(percent_decoded(password));
                format!("Basic {}", base64(&pair))
            });
        Some(PlainProxy {
            host: host.to_owned(),
            port: match port.filter(|port| !port.is_empty()) {
                Some(port) => port.parse().ok()?,
                None => 80,
            },
            authorization,
        })
    }

    /// One exchange on its own connection. A redirect is returned as it is, never followed.
    pub fn send(
        &self,
        method: &str,
        href: &str,
        host: &str,
        headers: &[(HeaderName, HeaderValue)],
        body: Option<&str>,
        within: Option<Duration>,
    ) -> io::Result<Response<Body>> {
        let address = (self.host.as_str(), self.port)
            .to_socket_addrs()?
            .next()
            .ok_or(io::ErrorKind::NotFound)?;
        let mut stream = match within {
            Some(within) => TcpStream::connect_timeout(&address, within)?,
            None => TcpStream::connect(address)?,
        };
        stream.set_read_timeout(within)?;
        stream.set_write_timeout(within)?;
        let mut head = format!("{method} {href} HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n")
            .into_bytes();
        for (name, value) in headers {
            if name != "host"
                && name != "connection"
                && name != "content-length"
                && name != "proxy-authorization"
            {
                head.extend([name.as_str().as_bytes(), b": ", value.as_bytes(), b"\r\n"].concat());
            }
        }
        if let Some(authorization) = &self.authorization {
            head.extend(format!("proxy-authorization: {authorization}\r\n").into_bytes());
        }
        if let Some(body) = body {
            head.extend(format!("content-length: {}\r\n", body.len()).into_bytes());
        }
        head.extend(b"\r\n");
        head.extend(body.unwrap_or("").as_bytes());
        stream.write_all(&head)?;
        let mut reader = BufReader::new(stream);
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let status: u16 = line
                .split(' ')
                .nth(1)
                .and_then(|code| code.trim().parse().ok())
                .ok_or_else(invalid)?;
            let mut response = Response::builder().status(status);
            let (mut length, mut chunked) = (None, false);
            loop {
                let mut header = Vec::new();
                reader.read_until(b'\n', &mut header)?;
                let header = header.strip_suffix(b"\n").ok_or_else(invalid)?;
                let header = header.strip_suffix(b"\r").unwrap_or(header);
                if header.is_empty() {
                    break;
                }
                let colon = header
                    .iter()
                    .position(|byte| *byte == b':')
                    .ok_or_else(invalid)?;
                let name = HeaderName::from_bytes(&header[..colon]).map_err(|_| invalid())?;
                let value = HeaderValue::from_bytes(header[colon + 1..].trim_ascii())
                    .map_err(|_| invalid())?;
                if name == "content-length" {
                    length = value
                        .to_str()
                        .ok()
                        .and_then(|text| text.parse::<u64>().ok());
                }
                if name == "transfer-encoding" {
                    chunked = value.as_bytes().to_ascii_lowercase().ends_with(b"chunked");
                }
                response = response.header(name, value);
            }
            if (100..200).contains(&status) {
                continue;
            }
            let body: Box<dyn Read + Send + Sync> = if matches!(status, 204 | 205 | 304) {
                Box::new(io::empty())
            } else if chunked {
                Box::new(Chunked {
                    reader,
                    left: 0,
                    done: false,
                })
            } else if let Some(length) = length {
                Box::new(reader.take(length))
            } else {
                Box::new(reader)
            };
            return response
                .body(Body::builder().reader(body))
                .map_err(|_| invalid());
        }
    }
}

struct Chunked {
    reader: BufReader<TcpStream>,
    left: u64,
    done: bool,
}

impl Read for Chunked {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.done || out.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            self.reader.read_line(&mut line)?;
            if line.trim().is_empty() {
                line.clear();
                self.reader.read_line(&mut line)?;
            }
            let size = line.trim().split(';').next().unwrap_or("");
            self.left = u64::from_str_radix(size.trim(), 16)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            if self.left == 0 {
                self.done = true;
                return Ok(0);
            }
        }
        let want = out
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let read = self.reader.read(&mut out[..want])?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= read as u64;
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_address_gives_its_place_and_its_credentials() {
        let plain = PlainProxy::parse("http://proxy.test").unwrap();
        assert_eq!(
            (plain.host.as_str(), plain.port, plain.authorization),
            ("proxy.test", 80, None)
        );
        let signed = PlainProxy::parse("HTTP://user:p%40ss@[::1]:3128/").unwrap();
        assert_eq!((signed.host.as_str(), signed.port), ("::1", 3128));
        assert_eq!(signed.authorization.as_deref(), Some("Basic dXNlcjpwQHNz"));
        assert_eq!(
            PlainProxy::parse("http://u@h:1")
                .unwrap()
                .authorization
                .as_deref(),
            Some("Basic dTo=")
        );
        assert_eq!(PlainProxy::parse("https://proxy.test"), None);
        assert_eq!(PlainProxy::parse("http://h:port"), None);
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }
}

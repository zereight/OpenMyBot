use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, StreamOwned};

use crate::remote::Address;

/// A header as it goes on the wire: its name in lower case, its value as Latin-1 bytes.
pub type Header = (String, Vec<u8>);

const MAX_REDIRECTS: usize = 20;
const MAX_HEAD_BYTES: usize = 256 * 1024;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// A header name HTTP allows, in lower case.
pub fn header_name(name: &str) -> Option<String> {
    let token = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte);
    (!name.is_empty() && name.bytes().all(token)).then(|| name.to_ascii_lowercase())
}

/// A header value HTTP allows: Latin-1 without line breaks, trimmed as `Headers` trims it.
pub fn header_value(text: &str) -> Option<Vec<u8>> {
    text.trim_matches(['\t', '\n', '\r', ' '])
        .chars()
        .map(|ch| {
            u8::try_from(u32::from(ch))
                .ok()
                .filter(|byte| !matches!(byte, 0 | b'\n' | b'\r'))
        })
        .collect()
}

pub fn set_header(headers: &mut Vec<Header>, name: &str, value: Vec<u8>) {
    match headers.iter_mut().find(|(existing, _)| existing == name) {
        Some(entry) => entry.1 = value,
        None => headers.push((name.to_owned(), value)),
    }
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

pub struct Response {
    pub status: u16,
    headers: Vec<Header>,
    pub body: Box<dyn Read + Send>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&[u8]> {
        self.headers
            .iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, value)| value.as_slice())
    }

    pub fn header_text(&self, name: &str) -> Option<String> {
        self.header(name)
            .map(|value| String::from_utf8_lossy(value).into_owned())
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// An HTTP proxy at `http://[user[:password]@]host[:port]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proxy {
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
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .filter(|_| bytes[at] == b'%')
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match hex {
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

pub fn base64(bytes: &[u8]) -> String {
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

impl Proxy {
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
        Some(Proxy {
            host: host.to_owned(),
            port: match port.filter(|port| !port.is_empty()) {
                Some(port) => port.parse().ok()?,
                None => 80,
            },
            authorization,
        })
    }
}

fn connect(host: &str, port: u16, within: Option<Duration>) -> io::Result<TcpStream> {
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for address in (host, port).to_socket_addrs()? {
        let attempt = match within {
            Some(within) => TcpStream::connect_timeout(&address, within),
            None => TcpStream::connect(address),
        };
        match attempt {
            Ok(stream) => {
                stream.set_read_timeout(within)?;
                stream.set_write_timeout(within)?;
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// The status and headers of one response, read a byte at a time so nothing past them is taken.
fn read_head(reader: &mut impl BufRead) -> io::Result<(u16, Vec<Header>)> {
    let mut taken = 0;
    let mut line = |reader: &mut dyn BufRead| -> io::Result<Vec<u8>> {
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line)?;
        taken += line.len();
        if taken > MAX_HEAD_BYTES || line.pop() != Some(b'\n') {
            return Err(invalid());
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(line)
    };
    let status_line = line(reader)?;
    let status = std::str::from_utf8(&status_line)
        .ok()
        .filter(|line| line.starts_with("HTTP/1."))
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(invalid)?;
    let mut headers = Vec::new();
    loop {
        let header = line(reader)?;
        if header.is_empty() {
            return Ok((status, headers));
        }
        let colon = header
            .iter()
            .position(|byte| *byte == b':')
            .ok_or_else(invalid)?;
        let name = std::str::from_utf8(&header[..colon])
            .ok()
            .and_then(header_name)
            .ok_or_else(invalid)?;
        headers.push((name, header[colon + 1..].trim_ascii().to_vec()));
    }
}

struct Chunked<R> {
    reader: R,
    left: u64,
    done: bool,
}

impl<R: BufRead> Read for Chunked<R> {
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
            let size = line.trim().split(';').next().unwrap_or("").trim();
            self.left = u64::from_str_radix(size, 16).map_err(|_| invalid())?;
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

/// A body that ends when the connection does: a server that closes without a TLS goodbye has still ended it.
struct UntilClosed<R>(R);

impl<R: Read> Read for UntilClosed<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self.0.read(out) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            other => other,
        }
    }
}

/// Speaks HTTP/1.1 to one server, one connection per request: directly, or through the proxy its route names
/// (an `https:` address through a tunnel, an `http:` one handed to the proxy whole, as curl does).
pub struct Client {
    proxy: Option<Proxy>,
    extra_roots: Option<Vec<u8>>,
    tls: OnceLock<Option<Arc<ClientConfig>>>,
}

impl Client {
    /// `extra_roots` is a PEM file's bytes: certificates trusted beside the ones this computer trusts.
    pub fn new(proxy: Option<Proxy>, extra_roots: Option<Vec<u8>>) -> Self {
        Client {
            proxy,
            extra_roots,
            tls: OnceLock::new(),
        }
    }

    fn tls(&self) -> io::Result<Arc<ClientConfig>> {
        self.tls
            .get_or_init(|| {
                let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
                let verifier = match &self.extra_roots {
                    Some(pem) => rustls_platform_verifier::Verifier::new_with_extra_roots(
                        CertificateDer::pem_slice_iter(pem).filter_map(Result::ok),
                        Arc::clone(&provider),
                    ),
                    None => rustls_platform_verifier::Verifier::new(Arc::clone(&provider)),
                }
                .ok()?;
                let config = ClientConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .ok()?
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(verifier))
                    .with_no_client_auth();
                Some(Arc::new(config))
            })
            .clone()
            .ok_or_else(invalid)
    }

    /// The server's answer, redirects followed; credentials are not carried to another origin.
    pub fn send(
        &self,
        verb: &str,
        target: &Address,
        headers: &[Header],
        body: Option<&str>,
        within: Option<Duration>,
    ) -> io::Result<Response> {
        let (mut verb, mut target, mut headers, mut body) =
            (verb.to_owned(), target.clone(), headers.to_vec(), body);
        for _ in 0..=MAX_REDIRECTS {
            let response = self.exchange(&verb, &target, &headers, body, within)?;
            let next = matches!(response.status, 301 | 302 | 303 | 307 | 308)
                .then(|| response.header_text("location"))
                .flatten()
                .and_then(|location| target.resolve(&location));
            let Some(next) = next else {
                return Ok(response);
            };
            if response.status == 303 || (matches!(response.status, 301 | 302) && verb == "POST") {
                verb = "GET".to_owned();
                body = None;
                headers.retain(|(name, _)| name != "content-type");
            }
            if next.origin() != target.origin() {
                headers.retain(|(name, _)| {
                    !matches!(
                        name.as_str(),
                        "authorization" | "cookie" | "proxy-authorization"
                    )
                });
            }
            target = next;
        }
        Err(invalid())
    }

    fn exchange(
        &self,
        verb: &str,
        target: &Address,
        headers: &[Header],
        body: Option<&str>,
        within: Option<Duration>,
    ) -> io::Result<Response> {
        let (host, port) = (target.bare_host(), target.port());
        let whole = self.proxy.as_ref().filter(|_| !target.secure());
        let mut stream: Box<dyn Stream> = match &self.proxy {
            Some(proxy) if whole.is_some() => Box::new(connect(&proxy.host, proxy.port, within)?),
            Some(proxy) => {
                let mut tunnel = connect(&proxy.host, proxy.port, within)?;
                let to = format!("{}:{port}", target.host());
                let mut ask = format!("CONNECT {to} HTTP/1.1\r\nhost: {to}\r\n");
                if let Some(authorization) = &proxy.authorization {
                    ask.push_str(&format!("proxy-authorization: {authorization}\r\n"));
                }
                tunnel.write_all(format!("{ask}\r\n").as_bytes())?;
                let (status, _) = read_head(&mut BufReader::with_capacity(1, &mut tunnel))?;
                if !(200..300).contains(&status) {
                    return Err(io::ErrorKind::ConnectionRefused.into());
                }
                Box::new(tunnel)
            }
            None => Box::new(connect(host, port, within)?),
        };
        if target.secure() {
            let name = ServerName::try_from(host.to_owned()).map_err(|_| invalid())?;
            let session = ClientConnection::new(self.tls()?, name).map_err(|_| invalid())?;
            stream = Box::new(StreamOwned::new(session, stream));
        }
        let place = if whole.is_some() {
            target.href()
        } else {
            target.rest().to_owned()
        };
        let mut head = format!(
            "{verb} {place} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\nuser-agent: node\r\n",
            target.authority()
        )
        .into_bytes();
        for (name, value) in headers {
            if !matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "content-length"
                    | "proxy-authorization"
                    | "transfer-encoding"
            ) {
                head.extend([name.as_bytes(), b": ", value, b"\r\n"].concat());
            }
        }
        if let Some(authorization) = whole.and_then(|proxy| proxy.authorization.as_ref()) {
            head.extend(format!("proxy-authorization: {authorization}\r\n").into_bytes());
        }
        if let Some(body) = body {
            head.extend(format!("content-length: {}\r\n", body.len()).into_bytes());
        }
        head.extend(b"\r\n");
        head.extend(body.unwrap_or("").as_bytes());
        stream.write_all(&head)?;
        stream.flush()?;
        let mut reader = BufReader::with_capacity(64 * 1024, stream);
        loop {
            let (status, headers) = read_head(&mut reader)?;
            if (100..200).contains(&status) {
                continue;
            }
            let value = |name: &str| {
                headers
                    .iter()
                    .find(|(existing, _)| existing == name)
                    .map(|(_, value)| value.to_ascii_lowercase())
            };
            let length = value("content-length")
                .and_then(|text| std::str::from_utf8(&text).ok()?.parse::<u64>().ok());
            let body: Box<dyn Read + Send> = if verb == "HEAD" || matches!(status, 204 | 205 | 304)
            {
                Box::new(io::empty())
            } else if value("transfer-encoding").is_some_and(|coding| coding.ends_with(b"chunked"))
            {
                Box::new(Chunked {
                    reader,
                    left: 0,
                    done: false,
                })
            } else if let Some(length) = length {
                Box::new(reader.take(length))
            } else {
                Box::new(UntilClosed(reader))
            };
            return Ok(Response {
                status,
                headers,
                body,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_address_gives_its_place_and_its_credentials() {
        let plain = Proxy::parse("http://proxy.test").unwrap();
        assert_eq!(
            (plain.host.as_str(), plain.port, plain.authorization),
            ("proxy.test", 80, None)
        );
        let signed = Proxy::parse("HTTP://user:p%40ss@[::1]:3128/").unwrap();
        assert_eq!((signed.host.as_str(), signed.port), ("::1", 3128));
        assert_eq!(signed.authorization.as_deref(), Some("Basic dXNlcjpwQHNz"));
        assert_eq!(
            Proxy::parse("http://u@h:1")
                .unwrap()
                .authorization
                .as_deref(),
            Some("Basic dTo=")
        );
        assert_eq!(Proxy::parse("https://proxy.test"), None);
        assert_eq!(Proxy::parse("http://h:port"), None);
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }

    #[test]
    fn a_header_is_a_token_and_a_latin_1_line() {
        assert_eq!(header_name("X-Org"), Some("x-org".to_owned()));
        assert_eq!(header_name("bad name"), None);
        assert_eq!(header_name(""), None);
        assert_eq!(header_value(" caf\u{e9}\t"), Some(b"caf\xe9".to_vec()));
        assert_eq!(header_value("a\nb"), None);
        assert_eq!(header_value("\u{4e2d}"), None);
    }
}

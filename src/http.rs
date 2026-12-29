//! A minimal HTTP/1.1 client for the few requests the reader makes, over TLS
//! for `https://`.
//!
//! One request per connection (`Connection: close`), one request at a time.
//! The response is read into a caller's buffer, which only needs to hold
//! small JSON bodies. Chunked bodies aren't supported: actix sends
//! `Content-Length` for small bodies.
//!
//! `reqwless` would do this, but depends on older `embedded-tls` and `defmt`
//! versions.
//!
//! `https://` uses TLS 1.3 (`embedded-tls`). The server certificate isn't
//! checked yet, see [`TlsTrust`].

use core::fmt::Write as _;
use core::net::Ipv4Addr;

use defmt::warn;
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpAddress, Stack};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, with_timeout};
use embedded_io_async::{Read, Write};
use embedded_tls::{Aes128GcmSha256, TlsConfig, TlsConnection, TlsContext, UnsecureProvider};
use esp_hal::rng::Trng;
use heapless::String;

use crate::config::TlsTrust;

/// Give up on a request after this long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// The TLS handshake needs a few more round trips and some ECC maths.
const TLS_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// A TLS record can hold 16 KB of data, plus header, padding and tag. The
/// read buffer must hold a whole record: servers can't be asked for smaller
/// ones reliably.
const TLS_READ_BUFFER: usize = 16_384 + 256;
/// Holds the ClientHello and our request, which are both small.
const TLS_WRITE_BUFFER: usize = 2048;

/// Connection buffers, static so they don't end up in a task's future or on
/// the stack. The mutex makes requests run one at a time.
struct Buffers {
    tcp_rx: [u8; 2048],
    tcp_tx: [u8; 1024],
    tls_read: [u8; TLS_READ_BUFFER],
    tls_write: [u8; TLS_WRITE_BUFFER],
}

static BUFFERS: Mutex<CriticalSectionRawMutex, Buffers> = Mutex::new(Buffers {
    tcp_rx: [0; 2048],
    tcp_tx: [0; 1024],
    tls_read: [0; TLS_READ_BUFFER],
    tls_write: [0; TLS_WRITE_BUFFER],
});

/// A parsed server URL: `http[s]://host[:port][/]`.
#[derive(Debug, defmt::Format)]
pub struct ServerUrl<'a> {
    pub tls: bool,
    pub host: &'a str,
    pub port: u16,
}

/// Parses `http://host[:port][/]` or `https://host[:port][/]`. Paths and IPv6
/// addresses aren't supported.
pub fn parse_http_url(url: &str) -> Option<ServerUrl<'_>> {
    let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else {
        (false, url.strip_prefix("http://")?)
    };
    let rest = rest.trim_end_matches('/');
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (rest, if tls { 443 } else { 80 }),
    };
    (!host.is_empty() && !host.contains('/')).then_some(ServerUrl { tls, host, port })
}

#[derive(Clone, Copy, Debug, defmt::Format)]
pub enum Method {
    Get,
    Put,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Put => "PUT",
        }
    }
}

/// A request without the server, which comes from the settings.
pub struct Request<'a> {
    pub method: Method,
    pub path: &'a str,
    /// Sent as `Authorization: Bearer ...`.
    pub token: Option<&'a str>,
    /// Sent as `application/json`.
    pub json: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum HttpError {
    /// The server URL in the settings can't be used, or the request doesn't
    /// fit into the header buffer.
    BadUrl,
    /// The host name couldn't be resolved.
    Dns,
    /// No TCP connection, e.g. connection refused.
    Connect,
    /// No complete answer in time.
    Timeout,
    /// The TLS handshake failed.
    Tls,
    /// Sending or receiving failed.
    Io,
    /// The answer isn't HTTP.
    Malformed,
}

#[derive(Debug)]
pub struct Response<'b> {
    pub status: u16,
    /// `None` if the body couldn't be read completely: chunked, or longer
    /// than the buffer.
    pub body: Option<&'b [u8]>,
}

/// Sends `request` to the server at `url` and reads the answer into `buf`.
pub async fn request<'b>(
    stack: Stack<'_>,
    url: &ServerUrl<'_>,
    trust: TlsTrust,
    request: &Request<'_>,
    buf: &'b mut [u8],
) -> Result<Response<'b>, HttpError> {
    let timeout = if url.tls {
        TLS_REQUEST_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    };
    let mut buffers = BUFFERS.lock().await;
    let len = with_timeout(timeout, send(stack, url, trust, &mut buffers, request, buf))
        .await
        .map_err(|_| HttpError::Timeout)??;
    parse_response(&buf[..len], len == buf.len())
}

/// Connects, sends the request and reads the answer. Returns how many bytes
/// were read into `buf`.
async fn send(
    stack: Stack<'_>,
    url: &ServerUrl<'_>,
    trust: TlsTrust,
    buffers: &mut Buffers,
    request: &Request<'_>,
    buf: &mut [u8],
) -> Result<usize, HttpError> {
    let ip = match url.host.parse::<Ipv4Addr>() {
        Ok(ip) => IpAddress::Ipv4(ip),
        // TODO: `.local` names need mDNS, which embassy-net doesn't resolve.
        Err(_) => stack
            .dns_query(url.host, DnsQueryType::A)
            .await
            .ok()
            .and_then(|addrs| addrs.first().copied())
            .ok_or(HttpError::Dns)?,
    };

    let head = request_head(url, request)?;
    let body = request.json.unwrap_or("");

    let mut socket = TcpSocket::new(stack, &mut buffers.tcp_rx, &mut buffers.tcp_tx);
    socket
        .connect((ip, url.port))
        .await
        .map_err(|_| HttpError::Connect)?;

    if !url.tls {
        let result = exchange(&mut socket, &head, body, buf).await;
        socket.close();
        return result;
    }

    let mut tls = TlsConnection::new(socket, &mut buffers.tls_read, &mut buffers.tls_write);
    // SNI: reverse proxies pick the certificate and backend by it. It must be
    // a DNS name, never an IP address (RFC 6066).
    let tls_config = if url.host.parse::<Ipv4Addr>().is_ok() {
        TlsConfig::new()
    } else {
        TlsConfig::new().with_server_name(url.host)
    }
    // Lets servers with an RSA certificate sign the handshake.
    .enable_rsa_signatures();
    // The radio is on, so the hardware RNG is a true random source.
    let rng = Trng::try_new().map_err(|_| HttpError::Tls)?;
    let provider = match trust {
        // No certificate check.
        TlsTrust::Insecure => UnsecureProvider::new::<Aes128GcmSha256>(rng),
    };
    tls.open(TlsContext::new(&tls_config, provider))
        .await
        .map_err(|e| {
            warn!("TLS handshake failed: {}", e);
            HttpError::Tls
        })?;

    let result = exchange(&mut tls, &head, body, buf).await;
    // Sends close_notify. The server may have closed already (`Connection:
    // close`), so errors don't matter.
    let mut socket = match tls.close().await {
        Ok(socket) | Err((socket, _)) => socket,
    };
    socket.close();
    result
}

fn request_head(url: &ServerUrl<'_>, request: &Request<'_>) -> Result<String<256>, HttpError> {
    let mut head: String<256> = String::new();
    write!(
        head,
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\n",
        request.method.as_str(),
        request.path,
        url.host,
        url.port
    )
    .map_err(|_| HttpError::BadUrl)?;
    if let Some(token) = request.token {
        write!(head, "Authorization: Bearer {token}\r\n").map_err(|_| HttpError::BadUrl)?;
    }
    if let Some(json) = request.json {
        write!(
            head,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            json.len()
        )
        .map_err(|_| HttpError::BadUrl)?;
    }
    head.push_str("Connection: close\r\n\r\n")
        .map_err(|_| HttpError::BadUrl)?;
    Ok(head)
}

/// Sends the request and reads the answer until the server closes the
/// connection, `Content-Length` bytes of body have arrived, or `buf` is full.
async fn exchange<C: Read + Write>(
    conn: &mut C,
    head: &str,
    body: &str,
    buf: &mut [u8],
) -> Result<usize, HttpError> {
    conn.write_all(head.as_bytes())
        .await
        .map_err(|_| HttpError::Io)?;
    conn.write_all(body.as_bytes())
        .await
        .map_err(|_| HttpError::Io)?;
    conn.flush().await.map_err(|_| HttpError::Io)?;

    let mut len = 0;
    while len < buf.len() {
        match conn.read(&mut buf[len..]).await {
            Ok(0) => break,
            Ok(n) => len += n,
            // Some servers reset the connection, or end TLS without
            // close_notify, after sending the whole answer.
            Err(_) if len > 0 => break,
            Err(_) => return Err(HttpError::Io),
        }
        if is_complete(&buf[..len]) {
            break;
        }
    }
    Ok(len)
}

/// Whether the headers and `Content-Length` bytes of body have arrived.
fn is_complete(response: &[u8]) -> bool {
    let Some(head_len) = head_len(response) else {
        return false;
    };
    let head = &response[..head_len];
    content_length(head).is_some_and(|length| response.len() >= head_len + length)
}

/// Splits the answer into status and body. `full` says the buffer filled up,
/// so the body may be cut off.
fn parse_response(response: &[u8], full: bool) -> Result<Response<'_>, HttpError> {
    let status = parse_status(response).ok_or(HttpError::Malformed)?;
    let Some(head_len) = head_len(response) else {
        // The status line is there, the rest didn't fit or didn't arrive.
        return Ok(Response { status, body: None });
    };
    let head = &response[..head_len];
    let body = &response[head_len..];

    let body = if header(head, "transfer-encoding").is_some() {
        None
    } else {
        match content_length(head) {
            Some(length) => body.get(..length),
            None if full => None,
            None => Some(body),
        }
    };
    Ok(Response { status, body })
}

/// "HTTP/1.1 204 No Content" → 204.
fn parse_status(response: &[u8]) -> Option<u16> {
    let line = core::str::from_utf8(response.get(..12)?).ok()?;
    line.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok()
}

/// Length of the headers, including the empty line after them.
fn head_len(response: &[u8]) -> Option<usize> {
    response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

fn content_length(head: &[u8]) -> Option<usize> {
    core::str::from_utf8(header(head, "content-length")?)
        .ok()?
        .parse()
        .ok()
}

/// The value of the first header called `name` (lower case), trimmed.
fn header<'h>(head: &'h [u8], name: &str) -> Option<&'h [u8]> {
    head.split(|&b| b == b'\n').skip(1).find_map(|line| {
        let colon = line.iter().position(|&b| b == b':')?;
        let (key, value) = line.split_at(colon);
        key.eq_ignore_ascii_case(name.as_bytes())
            .then(|| value[1..].trim_ascii())
    })
}

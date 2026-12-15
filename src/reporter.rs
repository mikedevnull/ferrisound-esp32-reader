//! Reports the tag state to the server: `PUT /api/v1/reader/state`.
//!
//! Follows "Reader behaviour" in the protocol: report after the first scan,
//! on every change and every 30 seconds; one request at a time; always the
//! current state; retries with [`Backoff`].
//!
//! `https://` URLs use TLS 1.3 (`embedded-tls`). The server certificate isn't
//! checked yet, see [`TlsTrust`].

use core::fmt::Write as _;
use core::net::Ipv4Addr;

use defmt::{info, warn};
use embassy_futures::select::{Either, select};
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpAddress, Stack};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use embedded_tls::{Aes128GcmSha256, TlsConfig, TlsConnection, TlsContext, UnsecureProvider};
use esp_hal::rng::Trng;
use heapless::String;
use static_cell::ConstStaticCell;

use crate::TAG;
use crate::backoff::Backoff;
use crate::config::{ReaderConfig, TlsTrust};
use crate::tag::TagUid;

/// Report again after this long even if nothing changed.
const HEARTBEAT: Duration = Duration::from_secs(30);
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

/// Connection buffers, static so they don't end up in the task's future or on
/// the stack. Only one request runs at a time.
struct Buffers {
    tcp_rx: [u8; 2048],
    tcp_tx: [u8; 1024],
    tls_read: [u8; TLS_READ_BUFFER],
    tls_write: [u8; TLS_WRITE_BUFFER],
}

static BUFFERS: ConstStaticCell<Buffers> = ConstStaticCell::new(Buffers {
    tcp_rx: [0; 2048],
    tcp_tx: [0; 1024],
    tls_read: [0; TLS_READ_BUFFER],
    tls_write: [0; TLS_WRITE_BUFFER],
});

const PATH: &str = "/api/v1/reader/state";

#[derive(Debug, defmt::Format)]
enum ReportError {
    /// `4xx`: wrong token or a bug in the reader. Don't retry quickly.
    Rejected(u16),
    /// `5xx`, timeout, no connection: retry with backoff.
    Temporary,
    /// The server URL in the settings can't be used.
    BadUrl,
}

#[embassy_executor::task]
pub async fn task(stack: Stack<'static>, config: &'static ReaderConfig) {
    let mut receiver = TAG.receiver().expect("only one reporter");
    let mut backoff = Backoff::new();
    let buffers = BUFFERS.take();

    // Waits for the first complete scan.
    let mut state = receiver.get().await;

    loop {
        stack.wait_config_up().await;

        let wait = match report(stack, config, buffers, state.as_ref()).await {
            Ok(()) => {
                backoff.reset();
                HEARTBEAT
            }
            Err(ReportError::Temporary) => {
                let delay = backoff.next_delay();
                warn!("report failed, retrying in {} s", delay.as_secs());
                delay
            }
            Err(e) => {
                // TODO: signal the error (LED).
                warn!("report rejected: {}", e);
                HEARTBEAT
            }
        };

        // A change during the request or the wait is sent right away.
        state = match select(Timer::after(wait), receiver.changed()).await {
            Either::First(()) => receiver.try_get().unwrap_or(state),
            Either::Second(new_state) => new_state,
        };
    }
}

async fn report(
    stack: Stack<'_>,
    config: &ReaderConfig,
    buffers: &mut Buffers,
    tag: Option<&TagUid>,
) -> Result<(), ReportError> {
    let url = parse_server_url(&config.server_url).ok_or(ReportError::BadUrl)?;

    let mut body: String<64> = String::new();
    match tag {
        Some(uid) => write!(body, r#"{{"tag":"{uid}"}}"#),
        None => write!(body, r#"{{"tag":null}}"#),
    }
    .map_err(|_| ReportError::BadUrl)?;

    let timeout = if url.tls {
        TLS_REQUEST_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    };
    let status = with_timeout(
        timeout,
        put(stack, &url, config.tls_trust, buffers, &config.token, &body),
    )
    .await
    .map_err(|_| ReportError::Temporary)??;

    match status {
        200..=299 => {
            info!("reported {=str}: {}", body.as_str(), status);
            Ok(())
        }
        400..=499 => Err(ReportError::Rejected(status)),
        _ => Err(ReportError::Temporary),
    }
}

/// Minimal HTTP/1.1 `PUT`, over TLS for `https://`. Returns the status code;
/// the body is ignored.
///
/// TODO: consider `edge-http` once more than one endpoint is needed.
/// (`reqwless` depends on older `embedded-tls` and `defmt` versions.)
async fn put(
    stack: Stack<'_>,
    url: &ServerUrl<'_>,
    trust: TlsTrust,
    buffers: &mut Buffers,
    token: &str,
    body: &str,
) -> Result<u16, ReportError> {
    let ip = match url.host.parse::<Ipv4Addr>() {
        Ok(ip) => IpAddress::Ipv4(ip),
        // TODO: `.local` names need mDNS, which embassy-net doesn't resolve.
        Err(_) => stack
            .dns_query(url.host, DnsQueryType::A)
            .await
            .ok()
            .and_then(|addrs| addrs.first().copied())
            .ok_or(ReportError::Temporary)?,
    };

    let mut head: String<256> = String::new();
    write!(
        head,
        "PUT {PATH} HTTP/1.1\r\nHost: {}:{}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        url.host,
        url.port,
        body.len()
    )
    .map_err(|_| ReportError::BadUrl)?;

    let mut socket = TcpSocket::new(stack, &mut buffers.tcp_rx, &mut buffers.tcp_tx);
    socket
        .connect((ip, url.port))
        .await
        .map_err(|_| ReportError::Temporary)?;

    if !url.tls {
        let status = exchange(&mut socket, &head, body).await;
        socket.close();
        return status;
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
    let rng = Trng::try_new().map_err(|_| ReportError::Temporary)?;
    let provider = match trust {
        // No certificate check.
        TlsTrust::Insecure => UnsecureProvider::new::<Aes128GcmSha256>(rng),
    };
    tls.open(TlsContext::new(&tls_config, provider))
        .await
        .map_err(|e| {
            warn!("TLS handshake failed: {}", e);
            ReportError::Temporary
        })?;

    let status = exchange(&mut tls, &head, body).await;
    // Sends close_notify. The server may have closed already (`Connection:
    // close`), so errors don't matter.
    let mut socket = match tls.close().await {
        Ok(socket) | Err((socket, _)) => socket,
    };
    socket.close();
    status
}

/// Sends the request and reads the status line.
async fn exchange<C: Read + Write>(
    conn: &mut C,
    head: &str,
    body: &str,
) -> Result<u16, ReportError> {
    conn.write_all(head.as_bytes())
        .await
        .map_err(|_| ReportError::Temporary)?;
    conn.write_all(body.as_bytes())
        .await
        .map_err(|_| ReportError::Temporary)?;
    conn.flush().await.map_err(|_| ReportError::Temporary)?;

    // "HTTP/1.1 204 ..." – the status line fits into the first read.
    let mut buf = [0u8; 64];
    let n = conn
        .read(&mut buf)
        .await
        .map_err(|_| ReportError::Temporary)?;

    parse_status(&buf[..n]).ok_or(ReportError::Temporary)
}

fn parse_status(response: &[u8]) -> Option<u16> {
    let line = core::str::from_utf8(response.get(..12)?).ok()?;
    line.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok()
}

/// A parsed server URL: `http[s]://host[:port][/]`.
#[derive(Debug, defmt::Format)]
pub struct ServerUrl<'a> {
    pub tls: bool,
    pub host: &'a str,
    pub port: u16,
}

/// Parses `http://host[:port][/]` or `https://host[:port][/]`. Paths and IPv6
/// addresses aren't supported.
pub fn parse_server_url(url: &str) -> Option<ServerUrl<'_>> {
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

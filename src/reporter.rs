//! Reports the tag state to the server: `PUT /api/v1/reader/state`.
//!
//! Follows "Reader behaviour" in the protocol: report after the first scan,
//! on every change and every 30 seconds; one request at a time; always the
//! current state; retries with [`Backoff`].

use core::fmt::Write as _;
use core::net::Ipv4Addr;

use defmt::{info, warn};
use embassy_futures::select::{Either, select};
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpAddress, Stack};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::Write as _;
use heapless::String;

use crate::TAG;
use crate::backoff::Backoff;
use crate::config::ReaderConfig;
use crate::tag::TagUid;

/// Report again after this long even if nothing changed.
const HEARTBEAT: Duration = Duration::from_secs(30);
/// Give up on a request after this long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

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

    // Waits for the first complete scan.
    let mut state = receiver.get().await;

    loop {
        stack.wait_config_up().await;

        let wait = match report(stack, config, state.as_ref()).await {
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
    tag: Option<&TagUid>,
) -> Result<(), ReportError> {
    let (host, port) = parse_http_url(&config.server_url).ok_or(ReportError::BadUrl)?;

    let mut body: String<64> = String::new();
    match tag {
        Some(uid) => write!(body, r#"{{"tag":"{uid}"}}"#),
        None => write!(body, r#"{{"tag":null}}"#),
    }
    .map_err(|_| ReportError::BadUrl)?;

    let status = with_timeout(
        REQUEST_TIMEOUT,
        put(stack, host, port, &config.token, &body),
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

/// Minimal HTTP/1.1 `PUT`. Returns the status code; the body is ignored.
///
/// TODO: consider `reqwless` or `edge-http` once more than one endpoint is needed.
async fn put(
    stack: Stack<'_>,
    host: &str,
    port: u16,
    token: &str,
    body: &str,
) -> Result<u16, ReportError> {
    let ip = match host.parse::<Ipv4Addr>() {
        Ok(ip) => IpAddress::Ipv4(ip),
        // TODO: `.local` names need mDNS, which embassy-net doesn't resolve.
        Err(_) => stack
            .dns_query(host, DnsQueryType::A)
            .await
            .ok()
            .and_then(|addrs| addrs.first().copied())
            .ok_or(ReportError::Temporary)?,
    };

    let mut rx = [0u8; 512];
    let mut tx = [0u8; 512];
    let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
    socket
        .connect((ip, port))
        .await
        .map_err(|_| ReportError::Temporary)?;

    let mut head: String<256> = String::new();
    write!(
        head,
        "PUT {PATH} HTTP/1.1\r\nHost: {host}:{port}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .map_err(|_| ReportError::BadUrl)?;

    socket
        .write_all(head.as_bytes())
        .await
        .map_err(|_| ReportError::Temporary)?;
    socket
        .write_all(body.as_bytes())
        .await
        .map_err(|_| ReportError::Temporary)?;
    socket.flush().await.map_err(|_| ReportError::Temporary)?;

    // "HTTP/1.1 204 ..." – the status line fits into the first read.
    let mut buf = [0u8; 64];
    let n = socket
        .read(&mut buf)
        .await
        .map_err(|_| ReportError::Temporary)?;
    socket.close();

    parse_status(&buf[..n]).ok_or(ReportError::Temporary)
}

fn parse_status(response: &[u8]) -> Option<u16> {
    let line = core::str::from_utf8(response.get(..12)?).ok()?;
    line.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok()
}

/// Splits `http://host[:port][/]` into host and port. HTTPS isn't supported.
pub fn parse_http_url(url: &str) -> Option<(&str, u16)> {
    let rest = url.strip_prefix("http://")?.trim_end_matches('/');
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (rest, 80),
    };
    (!host.is_empty()).then_some((host, port))
}

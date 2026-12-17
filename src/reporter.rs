//! Reports the tag state to the server: `PUT /api/v1/reader/state`.
//!
//! Follows "Reader behaviour" in the protocol: report after the first scan,
//! on every change and every 30 seconds; one request at a time; always the
//! current state; retries with [`Backoff`].
//!
//! The requests go through [`crate::http`], which also does `https://`.

use core::fmt::Write as _;

use defmt::{info, warn};
use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_time::{Duration, Timer};
use heapless::String;

use crate::TAG;
use crate::backoff::Backoff;
use crate::config::ReaderConfig;
use crate::http::{self, HttpError, Method, Request, parse_http_url};
use crate::tag::TagUid;

/// Report again after this long even if nothing changed.
const HEARTBEAT: Duration = Duration::from_secs(30);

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
                warn!("retrying the report in {} s", delay.as_secs());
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
    let url = parse_http_url(&config.server_url).ok_or(ReportError::BadUrl)?;

    let mut body: String<64> = String::new();
    match tag {
        Some(uid) => write!(body, r#"{{"tag":"{uid}"}}"#),
        None => write!(body, r#"{{"tag":null}}"#),
    }
    .map_err(|_| ReportError::BadUrl)?;

    let request = Request {
        method: Method::Put,
        path: PATH,
        token: Some(&config.token),
        json: Some(&body),
    };
    // Only the status matters, the body is small or empty.
    let mut buf = [0u8; 256];
    let status = match http::request(stack, &url, config.tls_trust, &request, &mut buf).await {
        Ok(response) => response.status,
        Err(HttpError::BadUrl) => return Err(ReportError::BadUrl),
        Err(e) => {
            warn!("report failed: {}", e);
            return Err(ReportError::Temporary);
        }
    };

    match status {
        200..=299 => {
            info!("reported {=str}: {}", body.as_str(), status);
            Ok(())
        }
        400..=499 => Err(ReportError::Rejected(status)),
        _ => Err(ReportError::Temporary),
    }
}

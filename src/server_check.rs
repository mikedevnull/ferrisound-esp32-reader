//! Checks the server URL and token before the first report, as described in
//! "Checking the settings" in the server's `docs/reader-protocol.md`:
//!
//! 1. `GET /api/info`: is this a ferrisound server that speaks API `1`?
//! 2. `GET /api/v1/reader/me` with the token: is the token accepted? The
//!    answer has the reader's label.
//!
//! Only [setup errors](CheckError::is_setup_error) mean the settings are
//! wrong. A server that can't be reached is retried: the reader may start
//! before the server, for example after a power cut.
//!
//! The mapping from status and body to [`CheckError`] is in plain functions
//! ([`check_info`], [`check_me`]), so it can be unit-tested on the host.

use core::fmt;

use defmt::{info, warn};
use embassy_net::Stack;
use embassy_time::Timer;
use heapless::String;
use serde::Deserialize;
use serde::de::{self, Deserializer, SeqAccess, Visitor};

use crate::backoff::Backoff;
use crate::config::ReaderConfig;
use crate::http::{self, HttpError, Method, Request, parse_http_url};

const INFO_PATH: &str = "/api/info";
const ME_PATH: &str = "/api/v1/reader/me";
/// The reader API this firmware speaks.
const API_VERSION: u64 = 1;
/// Holds the headers and a small JSON body, also behind a reverse proxy that
/// adds a few headers.
const RESPONSE_BUFFER: usize = 1024;

/// The reader's name in the web interface. Longer labels are cut.
pub type Label = String<64>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum CheckError {
    /// The server URL can't be parsed.
    BadUrl,
    /// DNS, no connection, timeout or `5xx`. Temporary: retried.
    Unreachable,
    /// `/api/info` is missing (`404`), isn't JSON or isn't ferrisound's.
    NotFerrisound,
    /// The server doesn't speak API `1`.
    Incompatible,
    /// `/me` → `401`: token missing or invalid.
    TokenRejected,
    /// `/me` → `403`: token known, but the reader isn't allowed.
    Forbidden,
    /// The TLS handshake failed: probably `https://` for a plain HTTP
    /// server, or a server without TLS 1.3.
    TlsFailed,
    /// Any other status, e.g. a redirect or `400`.
    Unexpected(u16),
}

impl CheckError {
    /// Whether the settings are wrong, so retrying doesn't help.
    pub fn is_setup_error(self) -> bool {
        !matches!(self, Self::Unreachable)
    }

    /// A message for the user, for the setup portal. [`Self::Unexpected`]
    /// leaves out the status code.
    pub fn message(self) -> &'static str {
        match self {
            Self::BadUrl => {
                "The server URL must look like http://192.168.1.10:8080 or https://ferrisound.example.org"
            }
            Self::Unreachable => "The server can't be reached.",
            Self::NotFerrisound => "Not a ferrisound server (or older than 0.2). Check the URL.",
            Self::Incompatible => "Server version not supported by this firmware.",
            Self::TokenRejected => "Token rejected. Copy the token again from the reader's page.",
            Self::Forbidden => "This reader isn't allowed on the server.",
            Self::TlsFailed => {
                "The secure connection failed. Check that the server uses https:// and supports TLS 1.3."
            }
            Self::Unexpected(_) => "The server gave an unexpected answer. Check the URL.",
        }
    }

    /// The status code for [`Self::Unexpected`].
    pub fn status(self) -> Option<u16> {
        match self {
            Self::Unexpected(status) => Some(status),
            _ => None,
        }
    }

    /// A non-zero number, to keep the error across a restart. See
    /// [`Self::from_code`].
    pub fn to_code(self) -> u32 {
        match self {
            Self::BadUrl => 1,
            Self::Unreachable => 2,
            Self::NotFerrisound => 3,
            Self::Incompatible => 4,
            Self::TokenRejected => 5,
            Self::Forbidden => 6,
            Self::TlsFailed => 7,
            Self::Unexpected(status) => 8 | (u32::from(status) << 16),
        }
    }

    pub fn from_code(code: u32) -> Option<Self> {
        Some(match code & 0xffff {
            1 => Self::BadUrl,
            2 => Self::Unreachable,
            3 => Self::NotFerrisound,
            4 => Self::Incompatible,
            5 => Self::TokenRejected,
            6 => Self::Forbidden,
            7 => Self::TlsFailed,
            8 => Self::Unexpected((code >> 16) as u16),
            _ => return None,
        })
    }
}

/// Checks until the server answers: returns the label, or the first setup
/// error. Retries with [`Backoff`] while the server can't be reached.
pub async fn wait_for_server(stack: Stack<'_>, config: &ReaderConfig) -> Result<Label, CheckError> {
    let mut backoff = Backoff::new();
    loop {
        stack.wait_config_up().await;
        match check(stack, config).await {
            Err(CheckError::Unreachable) => {
                // TODO: signal "no server" (LED).
                let delay = backoff.next_delay();
                warn!(
                    "server not reachable, checking again in {} s",
                    delay.as_secs()
                );
                Timer::after(delay).await;
            }
            result => return result,
        }
    }
}

/// Checks the server URL and the token once.
pub async fn check(stack: Stack<'_>, config: &ReaderConfig) -> Result<Label, CheckError> {
    let url = parse_http_url(&config.server_url).ok_or(CheckError::BadUrl)?;
    let mut buf = [0u8; RESPONSE_BUFFER];

    let request = Request {
        method: Method::Get,
        path: INFO_PATH,
        token: None,
        json: None,
    };
    let response = http::request(stack, &url, config.tls_trust, &request, &mut buf)
        .await
        .map_err(from_http)?;
    check_info(response.status, response.body)?;

    let request = Request {
        method: Method::Get,
        path: ME_PATH,
        token: Some(&config.token),
        json: None,
    };
    let response = http::request(stack, &url, config.tls_trust, &request, &mut buf)
        .await
        .map_err(from_http)?;
    check_me(response.status, response.body)
}

fn from_http(error: HttpError) -> CheckError {
    match error {
        HttpError::BadUrl => CheckError::BadUrl,
        HttpError::Dns | HttpError::Connect | HttpError::Timeout | HttpError::Io => {
            warn!("server check: {}", error);
            CheckError::Unreachable
        }
        HttpError::Tls => CheckError::TlsFailed,
        // Something answered, but not with HTTP.
        HttpError::Malformed => CheckError::NotFerrisound,
    }
}

/// `GET /api/info` → `{ "service": "ferrisound", "version": "0.2.0", "api": [1] }`
#[derive(Deserialize)]
struct Info<'a> {
    service: &'a str,
    #[serde(default)]
    version: Option<&'a str>,
    #[serde(default)]
    api: SupportsApi,
}

/// Maps the answer to `GET /api/info`.
pub fn check_info(status: u16, body: Option<&[u8]>) -> Result<(), CheckError> {
    match status {
        200..=299 => {}
        404 => return Err(CheckError::NotFerrisound),
        500..=599 => return Err(CheckError::Unreachable),
        _ => return Err(CheckError::Unexpected(status)),
    }
    let info: Info<'_> = body
        .and_then(|body| serde_json_core::from_slice(body).ok())
        .map(|(info, _)| info)
        .ok_or(CheckError::NotFerrisound)?;
    if info.service != "ferrisound" {
        return Err(CheckError::NotFerrisound);
    }
    info!(
        "ferrisound server {=str}",
        info.version.unwrap_or("(no version)")
    );
    if !info.api.0 {
        return Err(CheckError::Incompatible);
    }
    Ok(())
}

/// `GET /api/v1/reader/me` → `{ "id": "6f1c…", "label": "Living room" }`
#[derive(Deserialize)]
struct Me {
    label: LabelField,
}

/// Maps the answer to `GET /api/v1/reader/me`.
pub fn check_me(status: u16, body: Option<&[u8]>) -> Result<Label, CheckError> {
    match status {
        200..=299 => {}
        401 => return Err(CheckError::TokenRejected),
        403 => return Err(CheckError::Forbidden),
        500..=599 => return Err(CheckError::Unreachable),
        _ => return Err(CheckError::Unexpected(status)),
    }
    // The token is accepted, that's what counts. A label the reader can't
    // read is only shown as missing.
    let mut unescaped = [0u8; 256];
    let label = body
        .and_then(|body| serde_json_core::from_slice_escaped(body, &mut unescaped).ok())
        .map(|(me, _): (Me, _)| me.label.0);
    Ok(label.unwrap_or_else(|| {
        warn!("server check: can't read the reader's label");
        Label::new()
    }))
}

/// Whether the `api` list contains [`API_VERSION`]. Doesn't limit the
/// length of the list.
#[derive(Default)]
struct SupportsApi(bool);

impl<'de> Deserialize<'de> for SupportsApi {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ApiVisitor;

        impl<'de> Visitor<'de> for ApiVisitor {
            type Value = SupportsApi;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of API versions")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SupportsApi, A::Error> {
                let mut found = false;
                while let Some(version) = seq.next_element::<u64>()? {
                    found |= version == API_VERSION;
                }
                Ok(SupportsApi(found))
            }
        }

        deserializer.deserialize_seq(ApiVisitor)
    }
}

/// A string, cut to fit into [`Label`].
struct LabelField(Label);

impl<'de> Deserialize<'de> for LabelField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LabelVisitor;

        impl Visitor<'_> for LabelVisitor {
            type Value = LabelField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<LabelField, E> {
                let mut label = Label::new();
                for c in value.chars() {
                    if label.push(c).is_err() {
                        break;
                    }
                }
                Ok(LabelField(label))
            }
        }

        deserializer.deserialize_str(LabelVisitor)
    }
}

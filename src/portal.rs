//! Setup portal: used while the reader has no settings, after the server
//! check found a setup error, and when the BOOT button was held (see
//! [`crate::boot`]).
//!
//! Opens the open access point [`AP_SSID`] at [`AP_IP`], hands out addresses
//! with DHCP and serves a form for WiFi, server URL and token on port 80.
//! `GET /status` tells the page why the portal is open and the previous
//! settings, without the WiFi password and token. Once the settings are
//! stored, the reader restarts and checks them.
//!
//! With previous settings, the reader restarts by itself to check them again
//! when nobody uses the page, in case the server was the problem: after
//! [`IDLE_RESTART`], doubling each time up to [`IDLE_RESTART_MAX`]. The open
//! page keeps the portal alive by asking for `/status` every minute.
//!
//! TODO: captive portal DNS (`edge-captive`), so phones open the page by themselves

use core::net::{Ipv4Addr, SocketAddr};

use defmt::{info, warn};
use edge_dhcp::io::server::run as run_dhcp;
use edge_dhcp::server::{Server, ServerOptions};
use edge_nal::UdpBind;
use edge_nal_embassy::{Udp, UdpBuffers};
use embassy_executor::Spawner;
use embassy_futures::select::{Either3, select3};
use embassy_net::{Ipv4Cidr, Stack, StackResources, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::system::software_reset;
use esp_radio::wifi::ap::AccessPointConfig;
use esp_radio::wifi::{Config, Interface, WifiController};
use picoserve::extract::Form;
use picoserve::io::Write;
use picoserve::response::{Content, File, StatusCode};
use picoserve::routing::{get, get_service};
use serde::Serialize;

use crate::boot::{self, PortalReason};
use crate::config::ReaderConfig;
use crate::mk_static;
use crate::storage::SettingsStorage;
use crate::wifi::net_task;

pub const AP_SSID: &str = "ferrisound-reader";
pub const AP_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// Parallel HTTP connections. Browsers open several at once.
const WEB_TASKS: usize = 2;
/// Sockets: embassy-net's own DNS socket (the `dns` feature reserves one per
/// stack), the DHCP server, and one per web task.
const SOCKETS: usize = 2 + WEB_TASKS;

const FORM_HTML: &str = include_str!("portal.html");

/// Time for the browser to receive the response before the reader restarts.
const RESTART_DELAY: Duration = Duration::from_secs(2);

/// With previous settings: restart and check them again after this long
/// without a visit to the page. Doubles with every idle restart in a row.
const IDLE_RESTART: Duration = Duration::from_secs(10 * 60);
const IDLE_RESTART_MAX: Duration = Duration::from_secs(60 * 60);

/// Set once new settings are stored.
static RESTART: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// Set whenever someone uses the page.
static ACTIVITY: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// What the web tasks share.
struct State {
    storage: Mutex<CriticalSectionRawMutex, SettingsStorage>,
    /// The stored settings, if any. Empty fields in the form keep their
    /// secrets.
    previous: Option<ReaderConfig>,
    reason: Option<PortalReason>,
}

pub fn start(
    spawner: Spawner,
    mut controller: WifiController<'static>,
    storage: SettingsStorage,
    seed: u64,
    previous: Option<ReaderConfig>,
    reason: Option<PortalReason>,
) {
    let (stack, runner) = embassy_net::new(
        Interface::access_point(),
        embassy_net::Config::ipv4_static(StaticConfigV4 {
            address: Ipv4Cidr::new(AP_IP, 24),
            gateway: Some(AP_IP),
            dns_servers: Default::default(),
        }),
        mk_static!(StackResources<SOCKETS>, StackResources::new()),
        seed,
    );

    let ap = AccessPointConfig::default().with_ssid(AP_SSID.try_into().expect("short SSID"));
    if let Err(e) = controller.set_config(&Config::AccessPoint(ap)) {
        warn!("access point config rejected: {}", e);
        return;
    }
    // The controller must stay alive for the access point to keep running.
    mk_static!(WifiController<'static>, controller);
    info!(
        "setup portal: join WiFi '{=str}', open http://{}/",
        AP_SSID, AP_IP
    );

    spawner.spawn(net_task(runner).expect("net task free"));
    spawner.spawn(dhcp_task(stack).expect("dhcp task free"));
    let idle_restart = previous.is_some().then(idle_restart_delay);
    spawner.spawn(restart_task(idle_restart).expect("restart task free"));
    let state: &'static State = mk_static!(
        State,
        State {
            storage: Mutex::new(storage),
            previous,
            reason,
        }
    );
    for id in 0..WEB_TASKS {
        spawner.spawn(web_task(id, stack, state).expect("web task free"));
    }
}

#[embassy_executor::task]
async fn dhcp_task(stack: Stack<'static>) {
    let buffers = UdpBuffers::<1, 1024, 1024, 4>::new();
    let udp = Udp::new(stack, &buffers);
    let mut gateway = [Ipv4Addr::UNSPECIFIED];
    let options = ServerOptions::new(AP_IP, Some(&mut gateway));
    let mut server = Server::<_, 8>::new(|| Instant::now().as_secs(), AP_IP);
    let mut buf = [0u8; 1500];

    loop {
        let mut socket = match udp
            .bind(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 67))
            .await
        {
            Ok(socket) => socket,
            Err(e) => {
                warn!("DHCP bind failed: {}", e);
                Timer::after(Duration::from_secs(1)).await;
                continue;
            }
        };
        if let Err(e) = run_dhcp(&mut server, &options, &mut socket, &mut buf).await {
            warn!("DHCP server stopped: {}", e);
            Timer::after(Duration::from_secs(1)).await;
        }
    }
}

#[embassy_executor::task(pool_size = WEB_TASKS)]
async fn web_task(id: usize, stack: Stack<'static>, state: &'static State) -> ! {
    // GET and POST must share one route: picoserve answers 405 as soon as the
    // path matches, without trying other routes for the same path.
    let app = picoserve::Router::new()
        .route(
            "/",
            get_service(File::with_content_type(
                File::MIME_HTML,
                FORM_HTML.as_bytes(),
            ))
            .post(move |Form(settings): Form<ReaderConfig>| save(state, settings)),
        )
        .route("/status", get(move || async move { status(state) }));

    let config = picoserve::Config::const_default();
    let mut rx = [0u8; 1024];
    let mut tx = [0u8; 1024];
    let mut http = [0u8; 2048];

    picoserve::Server::new(&app, &config, &mut http)
        .listen_and_serve(id, stack, 80, &mut rx, &mut tx)
        .await
        .into_never()
}

/// `GET /status`: why the portal is open, and the previous settings without
/// the secrets.
#[derive(Serialize)]
struct Status<'a> {
    /// `"button"`, `"check"` or `null` (no settings yet).
    reason: Option<&'static str>,
    /// The server check's message.
    error: Option<&'static str>,
    /// The HTTP status, for unexpected answers.
    http_status: Option<u16>,
    wifi_ssid: &'a str,
    server_url: &'a str,
    has_wifi_password: bool,
    has_token: bool,
}

fn status(state: &State) -> Json {
    ACTIVITY.signal(());
    let previous = state.previous.as_ref();
    let error = match state.reason {
        Some(PortalReason::CheckFailed(error)) => Some(error),
        _ => None,
    };
    let status = Status {
        reason: state.reason.map(|reason| match reason {
            PortalReason::Button => "button",
            PortalReason::CheckFailed(_) => "check",
        }),
        error: error.map(|e| e.message()),
        http_status: error.and_then(|e| e.status()),
        wifi_ssid: previous.map_or("", |p| &p.wifi_ssid),
        server_url: previous.map_or("", |p| &p.server_url),
        has_wifi_password: previous.is_some_and(|p| !p.wifi_password.is_empty()),
        has_token: previous.is_some_and(|p| !p.token.is_empty()),
    };
    let mut json = Json(heapless::Vec::new());
    json.0
        .resize_default(json.0.capacity())
        .expect("within capacity");
    // Enough unless the SSID and URL are full of characters JSON escapes. If
    // it doesn't fit, the page just shows no previous settings.
    let len = serde_json_core::to_slice(&status, &mut json.0).unwrap_or_else(|_| {
        warn!("status doesn't fit");
        0
    });
    json.0.truncate(len);
    json
}

/// A JSON response body.
struct Json(heapless::Vec<u8, 1024>);

impl Content for Json {
    fn content_type(&self) -> &'static str {
        "application/json"
    }

    fn content_length(&self) -> usize {
        self.0.len()
    }

    async fn write_content<W: Write>(self, mut writer: W) -> Result<(), W::Error> {
        writer.write_all(&self.0).await
    }
}

async fn save(state: &State, mut settings: ReaderConfig) -> (StatusCode, &'static str) {
    ACTIVITY.signal(());
    info!("setup portal received {}", settings);
    if let Some(previous) = &state.previous {
        keep_secrets(&mut settings, previous);
    }
    if let Err(message) = settings.check() {
        return (StatusCode::BAD_REQUEST, message);
    }
    if let Err(e) = state.storage.lock().await.store(&settings).await {
        warn!("settings not stored: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "The settings could not be saved. Try again, or flash the reader again.",
        );
    }
    RESTART.signal(());
    (
        StatusCode::OK,
        "Saved. The reader restarts now, joins your WiFi and checks the server. \
         If something is wrong, this setup WiFi comes back and shows what.",
    )
}

/// The page never gets the WiFi password and token back, so empty fields
/// mean "keep the stored value", but only where the secret goes to the same
/// place: the token to the same server URL, the WiFi password to the same
/// WiFi name. Otherwise anyone who joins the portal could send the stored
/// token to their own server. An empty WiFi password for a new WiFi name
/// means an open network.
fn keep_secrets(settings: &mut ReaderConfig, previous: &ReaderConfig) {
    let same_server = normalize_url(&settings.server_url) == normalize_url(&previous.server_url);
    if settings.token.is_empty() && same_server {
        settings.token = previous.token.clone();
    }
    if settings.wifi_password.is_empty() && settings.wifi_ssid == previous.wifi_ssid {
        settings.wifi_password = previous.wifi_password.clone();
    }
    settings.tls_trust = previous.tls_trust;
}

fn normalize_url(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

/// [`IDLE_RESTART`], doubled for each idle restart in a row, at most
/// [`IDLE_RESTART_MAX`].
fn idle_restart_delay() -> Duration {
    let factor = 1u64 << boot::idle_restarts().min(8);
    (IDLE_RESTART * factor as u32).min(IDLE_RESTART_MAX)
}

/// Restarts the reader once settings are stored, or after `idle_restart`
/// without a visit.
#[embassy_executor::task]
async fn restart_task(idle_restart: Option<Duration>) {
    if let Some(delay) = idle_restart {
        info!(
            "with no visit to the setup page, checking the settings again in {} min",
            delay.as_secs() / 60
        );
    }
    loop {
        let idle = async {
            match idle_restart {
                Some(delay) => Timer::after(delay).await,
                None => core::future::pending::<()>().await,
            }
        };
        match select3(RESTART.wait(), ACTIVITY.wait(), idle).await {
            Either3::First(()) => break,
            Either3::Second(()) => {}
            Either3::Third(()) => {
                info!("nobody used the setup page, checking the settings again");
                boot::restart_after_idle();
            }
        }
    }
    info!("restarting with the new settings");
    boot::clear_idle_restarts();
    Timer::after(RESTART_DELAY).await;
    software_reset();
}

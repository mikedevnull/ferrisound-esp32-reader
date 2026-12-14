# Implementation plan: check server URL and token

After setup and on every boot, the reader checks that its server URL points to a
ferrisound server and that its token is accepted, and it reports what is wrong.
The approach is "save, reboot, verify": the portal stays in pure access-point
mode, the reader checks in station mode, and if a setup error is found it goes
back to the portal and shows the error there.

The server side (`GET /api/info`, `GET /api/v1/reader/me`) is planned in
`ferrisound/docs/plans/reader-setup-check.md` and documented in the server's
`docs/reader-protocol.md` ("Checking the settings"). It has to ship first.

## Prerequisites

These are existing TODOs. The check makes little sense without them:

- `config::store`/`config::load` backed by flash (see the TODO in
  `src/config.rs`), with a reboot into station mode after saving.
- A way back into the portal, both forced (button held during boot) and
  programmatic (this plan).

If these aren't done yet, do them first, as their own commits.

## Behaviour

| Result | Kind | What the reader does |
|---|---|---|
| URL can't be parsed (not `http://host[:port]`) | setup error | Portal with error |
| DNS failure, connection refused, timeout, `5xx` | temporary | Retry with `Backoff`, stay in station mode, LED "no server" |
| `/api/info` → `404`, not JSON, `service != "ferrisound"` | setup error | Portal: "Not a ferrisound server (or older than 0.2). Check the URL." |
| `/api/info` → `api` doesn't contain `1` | setup error | Portal: "Server version not supported by this firmware." |
| `/me` → `401` | setup error | Portal: "Token rejected. Copy the token again from the reader's page." |
| `/me` → `403` | setup error | Portal: "This reader isn't allowed on the server." |
| `/me` → `200` | ok | Log "connected as *label*", start `reporter::task` |

The important rule: **only setup errors send the reader back to the portal.**
A reader that boots before the server, for example after a power cut, must keep
retrying and not lose its working setup.

Once the reader has passed the check, the reporter's existing handling applies
(the protocol says to keep going on `401` at runtime). This plan doesn't
change it.

## Step 1: Small HTTP client module

`refactor: move the HTTP request code out of the reporter`

`reporter::put` is hand-written and returns only the status. The check needs
`GET` and a small response body.

- New `src/http.rs`:
  - `parse_http_url` (moved from `reporter.rs`)
  - `request(stack, url, method, path, token: Option<&str>, body: Option<&str>,
    buf: &mut [u8]) -> Result<Response<'_>, HttpError>`, where `Response`
    holds `status: u16` and `body: &[u8]` (cut to `buf`, which is enough for
    small JSON bodies)
  - `HttpError { BadUrl, Dns, Connect, Timeout, Io, Malformed }`. The variants
    are detailed enough for the check's messages and logs.
  - Read until the connection closes (`Connection: close` is already sent),
    then split headers from body at `\r\n\r\n`. Chunked encoding isn't
    needed: actix sends `Content-Length` for these small bodies. If a reverse
    proxy uses chunking anyway, treat the body as malformed, and the check
    reports it as "not a ferrisound server".
- `reporter::report` uses `http::request`. Its behaviour doesn't change.
- Alternative: `reqwless` (no_std, works with embassy-net, has TLS later).
  Check its code size before choosing it. The hand-written version is
  ~100 lines and enough for two endpoints.
- Sockets: the check runs before the reporter starts, so `wifi::SOCKETS` (4)
  is still enough.

## Step 2: The check

`feat: check server URL and token on boot`

- Dependency: `serde-json-core` (no_std, works with the `serde` already in use).
- New `src/server_check.rs`:

  ```rust
  pub enum CheckError {
      BadUrl,
      Unreachable,                // DNS/connect/timeout/5xx: temporary
      NotFerrisound,              // 404, not JSON, wrong service
      Incompatible,               // api doesn't contain 1
      TokenRejected,              // 401
      Forbidden,                  // 403
      Unexpected(u16),            // other 4xx: setup error, show the code
  }

  impl CheckError {
      pub fn is_setup_error(&self) -> bool { !matches!(self, Self::Unreachable) }
  }

  pub async fn check(stack, config) -> Result<heapless::String<64> /* label */, CheckError>
  ```

  - `GET /api/info` → `#[derive(Deserialize)] struct Info<'a> { service: &'a str,
    api: heapless::Vec<u8, 4> }`. Unknown fields are ignored (`version` is
    only logged).
  - Then `GET /api/v1/reader/me` with the token → `struct Me<'a> { label: &'a str }`.
  - 5 s timeout per request, the same as the reporter.
- Keep status/body → `CheckError` mapping in plain functions (no stack, no
  async), so it can be unit-tested once there is a host test target.
- `defmt::Format` for `CheckError`. Never log the token.

## Step 3: Wire it into boot, fall back to the portal

`feat: return to the setup portal when the server check fails`

- `src/bin/main.rs`, station path: after `stack.wait_config_up()`, loop
  `server_check::check` with `Backoff` until it returns `Ok` or a setup error.
  - `Ok(label)`: spawn `reporter::task` as today.
  - Setup error: remember the error and reboot into the portal.
- Passing the error to the portal across the reboot: an RTC-memory static
  (`#[esp_hal::ram(unstable(rtc_fast, persistent))]`) with a magic value and
  the `CheckError` code. It survives a software reset but not a power cycle.
  That is fine, because the next boot just checks again. Then
  `esp_hal::system::software_reset()`.
  - `config::load` must then return the stored config *and* say "start the
    portal". Add something like `BootMode { Station(cfg), Portal { previous:
    Option<cfg>, error: Option<CheckError> } }`.
  - Alternative without a reboot: stop the station and reconfigure the
    controller as an access point in the same boot. This is harder, because
    the controller and the stack belong to `station_task`/`net_task`. Only do
    it if the reboot turns out to be a problem.
- While the server is unreachable: log each attempt. LED signalling stays a
  TODO, the same as in the reporter.

## Step 4: Show the error in the portal

`feat: show the last server check error in the setup portal`

- `portal.html` is static (`include_str!`). Choose one:
  - render it with a few `{placeholders}` replaced into a `heapless::String`
    or a buffer, or
  - keep the HTML static and add `GET /status` returning JSON, which a small
    script in the page shows. This keeps the HTML cacheable and simple.
- Show the error message from the table above.
- Pre-fill SSID and server URL from the previous config. **Don't** send the
  WiFi password or token back to the browser. An empty field means "keep the
  stored value" (`save` merges with the previous config).
- After saving: the response says the reader restarts and checks the settings,
  then it reboots (see the prerequisites).

## Step 5: Docs

`docs: describe the server check`

- README: what the reader does on boot, what the portal errors mean, and that
  a reader whose server is down keeps retrying rather than resetting itself.
- `src/lib.rs` task diagram: add the check before `reporter::task`.

## Testing by hand

Against `just dev` on the server, with the firmware flashed:

- correct URL and token → "connected as …", reports arrive
- server stopped → retries, recovers when the server starts, no portal
- URL pointing to another HTTP server (e.g. the router) → portal, "not ferrisound"
- port of something that isn't HTTP → unreachable or not ferrisound, never a hang
- token regenerated in the web UI → portal, "token rejected"
- reader deleted in the web UI → portal, "token rejected"

## Out of scope / later

- HTTPS (the URL parser rejects `https://`; `reqwless` + `embedded-tls` would
  make it possible).
- mDNS for `.local` server names.
- Checking the server from within the portal (AP+STA mode).
- LED patterns for each state.

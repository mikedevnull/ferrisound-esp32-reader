# ferrisound-esp32-reader

Firmware for [ferrisound](https://github.com/mikedevnull/ferrisound) tag readers:
an ESP32 with an MFRC522 RFID module. Put a tag on the reader, and the reader tells
the ferrisound server, which then plays the tag's card.

> [!WARNING]
> First draft. It compiles, but hasn't run on hardware yet. See [Status](#status).

Stack: Rust (`no_std`) · [esp-hal](https://github.com/esp-rs/esp-hal) · esp-rtos/embassy ·
esp-radio · embassy-net · [picoserve](https://crates.io/crates/picoserve) ·
[mfrc522](https://crates.io/crates/mfrc522)

## Hardware

- ESP32-DevKitC V4 (ESP32-WROOM-32E)
- MFRC522 module ("RC522"), 3.3 V only

| MFRC522 | ESP32 | Note |
|---|---|---|
| SDA (NSS) | GPIO5 | chip select |
| SCK | GPIO18 | VSPI |
| MOSI | GPIO23 | VSPI |
| MISO | GPIO19 | VSPI |
| IRQ | not connected | the reader polls |
| GND | GND | |
| RST | GPIO22 | |
| 3.3V | 3V3 | **not 5 V** |

The pins are set in `src/bin/main.rs`.

## Development

Requirements: the Xtensa Rust toolchain via [espup](https://github.com/esp-rs/espup) and
[espflash](https://github.com/esp-rs/espflash).

```sh
cargo install espup espflash
espup install                # installs the `esp` toolchain, see rust-toolchain.toml
source ~/export-esp.sh       # in every new shell, puts the Xtensa linker on PATH
```

Build and flash with the board connected over USB:

```sh
cargo build --release
cargo run --release          # flash, then show the defmt log (espflash monitor)
```

Log levels are set with `DEFMT_LOG` in `.cargo/esp-config.toml`.

### Settings

A reader needs four settings: WiFi name and password, server URL and reader token (see
the server's `docs/reader-protocol.md`).

Without settings, the reader starts the **setup portal**: join the open WiFi
`ferrisound-reader` and open <http://192.168.4.1/>. After saving, the reader keeps the
settings in flash, restarts and joins your WiFi. They survive restarts and firmware
updates, as long as the flash isn't erased. They are stored unencrypted.

Use an IP address or a DNS name in the server URL for now: `.local` names need mDNS, which
isn't implemented yet.

`https://` URLs work (TLS 1.3 only), but the reader **doesn't check the server's
certificate yet**: the connection is encrypted, but someone in your network could pretend to
be the server and read the reader token. The setup page shows a warning.

There is no way back into the portal on the device yet. To change the settings, for example
after a typo in the WiFi password, erase them over USB:

```sh
espflash erase-parts --partition-table partitions.csv settings
```

For development, the settings can also be given at build time. They then take precedence
over the stored ones:

```sh
export FERRISOUND_WIFI_SSID="MyWiFi"
export FERRISOUND_WIFI_PASSWORD="..."
export FERRISOUND_SERVER_URL="http://192.168.1.10:8080"
export FERRISOUND_READER_TOKEN="fs_..."
cargo run --release
```

The settings live in their own partition, see `partitions.csv`. `cargo run` flashes that
table. When calling `espflash flash` directly, add `--partition-table partitions.csv`,
otherwise settings can't be saved.

## Flash from the browser

The latest release can be flashed without any tools at
<https://mikedevnull.github.io/ferrisound-esp32-reader/> (Chrome, Edge or Opera on desktop).
Release binaries contain no settings, so a new reader starts the setup portal. To set up a
reader again, flash it and choose to erase the device.

## Releases

Releases are made with [release-please](https://github.com/googleapis/release-please). It
reads the [conventional commit](https://www.conventionalcommits.org/) messages on `main` and
keeps a release PR open that bumps the version in `Cargo.toml` and updates `CHANGELOG.md`.
Merging that PR tags the release. `.github/workflows/release.yml` then builds the firmware,
attaches the merged flash image (`.bin`, flash at offset 0) and the ELF to the GitHub
Release, and deploys the web flasher in `web/` to GitHub Pages.

## How it works

| Module | Task |
|---|---|
| `rfid` | Polls the MFRC522 every 100 ms, debounces removals (`tag::Debouncer`) and publishes the current tag |
| `reporter` | `PUT /api/v1/reader/state` on every change and every 30 s, with retries and backoff (`backoff`). HTTP or HTTPS (`embedded-tls`) |
| `wifi` | Station mode: joins the configured WiFi and reconnects |
| `portal` | Access point, DHCP server and setup page, used while there are no settings. Stores them and restarts |
| `config` | Reader settings and their checks, build-time settings |
| `storage` | Keeps the settings in the `settings` flash partition (`sequential-storage`) |

## Status

Works in the sketch:

- [x] Project setup, CI build, clippy, fmt
- [x] Reading tags, debouncing, reporting as the protocol describes
- [x] WiFi station mode with reconnect
- [x] Access point with DHCP and a setup form
- [x] Settings stored in flash, restart after saving

Still to do:

- [ ] Run on real hardware
- [ ] Captive portal DNS (`edge-captive`), so phones open the setup page by themselves
- [ ] A way back into the portal (button at boot, or after repeated WiFi failures)
- [ ] mDNS for `ferrisound.local` server URLs
- [ ] Check the server certificate for `https://` (built-in public CA roots, later an own CA)
- [ ] Status LED (connected, tag read, errors)
- [ ] Host-side unit tests for `tag`, `backoff` and the URL/HTTP parsing (move them into a separate crate)
- [ ] OTA updates

## License

[AGPL-3.0-or-later](LICENSE), like ferrisound.

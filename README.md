# chordis-bridge

Host OS input source synchronization helper for [zmk-chord-input-system](https://github.com/matoi/zmk-chord-input-system) (Chordis).

Monitors host OS keyboard input sources (read-only, no Accessibility or Input Monitoring permissions required) and notifies Chordis ZMK keyboards over a vendor-defined Raw HID interface (Usage Page `0xFF9C`, Usage `0x01`, 20-byte Input/Output reports, USB + BLE) using the minimal bidirectional protocol (**v4**, numeric input source IDs `0..=254` plus `0xFF` for unmapped sources, dynamic USB/BLE profile switching with DT labels, on-demand liveness probes, and bidirectional `&cdis_layer` / `&cdis_prof` sync).

## Requirements

- **Runtime**: macOS 13+ (recommended for **System Settings → Login Items** toggle). No external runtime (such as Rust or Homebrew libraries) is required — the built binary links only against built-in macOS system frameworks.
- **Build from source**: Rust toolchain (`cargo` / `rustc`).

## Architecture

```text
chordis-bridge/
├── crates/
│   ├── protocol/      20-byte binary protocol v4 encode/decode & constants (zero dependencies)
│   └── core/          Multi-keyboard session coordinator, coalescing, multi-source slot mapping & TOML config
├── app/
│   └── src/
│       ├── transport/     OS HID adapter (macOS: IOKit.hid / IOHIDManager on main CFRunLoop)
│       ├── ime/           OS input source observer & enumerator (macOS: Carbon TIS + distributed notifications)
│       ├── launch_agent.rs macOS Login Item (SMAppService.mainApp) & standalone LaunchAgent fallback
│       └── ui/            Menu bar / tray app (macOS: native NSStatusBar + --headless mode)
└── scripts/
    ├── install-launchagent.sh     Build, install ~/.local/bin/chordis-bridge, register & start LaunchAgent
    └── uninstall-launchagent.sh   Stop and remove LaunchAgent (optionally remove binary)
```

## Protocol v4 Overview

`chordis-bridge` uses a minimal bidirectional 20-byte fixed protocol (`VERSION = 0x04`). Legacy v1–v3 firmware is intentionally rejected with `VersionMismatch` (`C!`).

Version compatibility: `chordis-bridge v0.4.x` pairs with `zmk-chord-input-system v0.4.x` (minor versions `0.X` align with Host Sync protocol `vX`, while patch releases evolve independently in each repository).

- **Host → Keyboard**:
  - `CMD_QUERY (0x01)`: read-only handshake
  - `CMD_SOURCE (0x02)`: `byte 4` = `source_id` (`0..=254` or `0xFF`), `byte 5` = `flags` (`bit 0` = `REQ_FLAG_SUPPRESS_LAYER`)
  - `CMD_BYE (0x03)`: pause / exit fallback
  - `CMD_SET_PROFILE (0x04)`: `byte 4` = `profile_id` (`0..=254`, or `0xFF` = reset to keyboard DT default)
  - `CMD_GET_PROFILE (0x05)`: `byte 4` = `index`, `byte 5` = `chunk` (`0` or `1`, 12-byte UTF-8 label chunks up to 24 bytes)
- **Keyboard → Host**:
  - `RSP_ACK (0x01)` / `RSP_EVT (0x02)`: `source_id`, `flags`, `sender`, `active_layer`, `profile_id`, `profile_count`, `flags2` (`PROFILE_CHANGED`, `PROFILE_IS_OVERRIDE`, `CAP_TRACE`, `TRACE_ACTIVE`)
  - `RSP_PROFILE (0x03)`: profile metadata + 12-byte UTF-8 label chunk
  - `RSP_TRACE (0x04)` (v4 backwards-compatible extension, opt-in via `CMD_TRACE_CTL (0x06)`): live keystroke timing telemetry (combo gap/rollover/reject, thumb postfix/sequential/3-key, built-in hold-tap resolution) without reflashing firmware. Emits zero packets when inactive and auto-disables on lease expiry, disconnect, endpoint switch, or `BYE`.
  - Unsolicited `RSP_EVT` reports let keyboards mirror standalone `&cdis_layer` / `&cdis_prof` changes to the menu bar UI and run on-demand liveness probes (`SYNC_REQ`) for automatic fallback if the bridge exits abnormally.
  - On connect, `chordis-bridge` sends `QUERY` and immediately prioritizes `SOURCE` before fetching profile labels in the background (`GET_PROFILE`), adding zero latency to initial IME synchronization.

Input source switching itself stays on the OS/keyboard side (standard HID keys such as `LANG1`/`LANG2`, OS shortcuts, or IME shortcuts); `chordis-bridge` never switches OS input sources itself and only observes and broadcasts the resolved numeric ID.

## Install via Homebrew (macOS, Recommended)

```bash
brew install matoi/tap/chordis-bridge
```

This builds `chordis-bridge` from source locally (no Gatekeeper warning, no TCC permissions needed) and packages `ChordisBridge.app` alongside the `chordis-bridge` CLI.

See [matoi/homebrew-tap](https://github.com/matoi/homebrew-tap#chordis-bridge) (or run `brew info matoi/tap/chordis-bridge`) for placing `ChordisBridge.app` in `~/Applications`, enabling **Launch at Login**, logs, and upgrades.

## Build & Run from Source (macOS)

```bash
# Run unit tests (protocol + core + app)
cargo test --workspace

# Build release binary
cargo build --release

# Inspect enabled macOS input sources and auto-assigned IDs
./target/release/chordis-bridge --list-input-sources

# Preview or write auto-generated config.toml
./target/release/chordis-bridge --generate-config
./target/release/chordis-bridge --write-config

# Run as macOS menu bar app (no Dock icon)
./target/release/chordis-bridge

# Run in terminal with verbose protocol/source logging (useful for hardware testing)
./target/release/chordis-bridge --headless --debug

# Stream and summarize live keystroke timing (works while menu bar daemon is running)
./target/release/chordis-bridge --trace-timing
./target/release/chordis-bridge --trace-timing --trace-only combo,thumb --trace-jsonl /tmp/timing.jsonl
```

### CLI Options

| Option | Description |
| --- | --- |
| `--headless` | Run without menu bar UI (terminal daemon mode) |
| `--debug`, `-v` | Print verbose protocol and input source events to stderr |
| `--enable-chord-layer` | Start with Chord Input layer enabled (overrides `config.toml`) |
| `--disable-chord-layer` | Start with Chord Input layer disabled / default layout (overrides `config.toml`) |
| `--config <PATH>` | Custom config file path (default: `~/.config/chordis-bridge/config.toml`) |
| `--list-input-sources` | Print all enabled macOS keyboard input sources and their auto-assigned IDs, then exit |
| `--generate-config` | Print a `config.toml` generated from currently enabled macOS input sources, then exit |
| `--write-config` | Write the auto-generated `config.toml` to `--config` path (fails if file exists unless `--force` is given) |
| `--force` | Allow `--write-config` to overwrite an existing config file |
| `--trace-timing` | Stream and summarize live keystroke timing telemetry (no firmware reflash needed; connects to running daemon via Unix socket IPC or falls back to standalone HID mode) |
| `--trace-only <CATS>` | Filter timing trace categories: `combo`, `thumb`, `ht` (comma-separated, default: all) |
| `--trace-device <NAME>` | Filter timing trace to a matching keyboard name, transport (`USB`/`BLE`), or numeric id |
| `--trace-anon` | Mask physical positions and kana IDs on the keyboard during timing trace |
| `--trace-quiet` | Suppress per-event lines and print only the final summary on exit |
| `--trace-jsonl <PATH>` | Write raw timing trace events to `PATH` as JSON Lines |
| `--log-file <PATH>` | Write timestamped logs (`YYYY-MM-DD HH:MM:SS.mmm`) to `PATH` with automatic rotation |
| `--log-max-bytes <N>` | Rotate log file after `N` bytes (default: `1048576` = 1 MiB, keeps 1 backup `.1`) |
| `--version`, `-V` | Show version information |

> **Single-instance guard**: `chordis-bridge` holds an advisory `flock` lock (`~/Library/Caches/chordis-bridge/chordis-bridge.lock`). Starting a second instance while one is already running exits cleanly with an error message showing the active PID. One-shot commands (`--list-input-sources`, `--generate-config`, `--write-config`) do not acquire the lock.

## Auto-Start at Login (macOS LaunchAgent)

### Install & Start

Run `scripts/install-launchagent.sh` to build the release binary, install it to `~/.local/bin/chordis-bridge`, register `~/Library/LaunchAgents/com.matoi.chordis-bridge.plist`, and start it immediately under `launchd`:

```bash
# Recommended: follow ~/.config/chordis-bridge/config.toml at startup
./scripts/install-launchagent.sh

# Optional: pin startup mode explicitly in the LaunchAgent plist
./scripts/install-launchagent.sh --disable-chord-layer
./scripts/install-launchagent.sh --enable-chord-layer

# Optional: enable verbose logging in ~/Library/Logs/chordis-bridge.log
./scripts/install-launchagent.sh --debug
```

### Everyday Control & Troubleshooting

- **Toggle auto-start**: Use **Launch at Login** in the menu bar, or toggle **chordis-bridge** under **System Settings → General → Login Items & Extensions → Allow in the Background**.
- **Switch profile & layout mode per keyboard**: Hover any connected keyboard under **Keyboards** in the menu bar to switch its active `zmk,chord-input-profile` (on both USB and BLE), reset it to the keyboard default, or toggle **Enable Chord Input Layer** for that keyboard without modifying `~/.config/chordis-bridge/config.toml`. To set defaults on startup/connect, edit `disable_chord_layer` or `profile` in `config.toml` (and choose **Settings & Config → Reload Config** if needed).
- **Quit & Restart**: Choosing **Quit chordis-bridge** exits cleanly (`SuccessfulExit = false` prevents `launchd` from respawning after an intentional quit, while still respawning on crashes). To restart under `launchd`, run:
  ```bash
  launchctl kickstart -k "gui/$(id -u)/com.matoi.chordis-bridge"
  ```
- **Logs**:
  ```bash
  tail -f ~/Library/Logs/chordis-bridge.log
  ```
- **Update binary after `git pull`**: Re-run `./scripts/install-launchagent.sh`.
- **Uninstall**:
  ```bash
  ./scripts/uninstall-launchagent.sh --remove-bin
  ```

## Menu Bar Indicators

| Title | Meaning |
| :-: | --- |
| `C<badge>` | Keyboard(s) ready, Chordis mode, active source badge (e.g. `CA`, `Cあ`, `Cア`, `C한`, `C?`) |
| `C<badge>!` | Active OS source ID is not configured on the connected keyboard (fell back to default layer `L0`; details shown in the menu) |
| `R<badge>` | Keyboard(s) ready, default layout mode (`SUPPRESS_LAYER`), active source badge (e.g. `RA`, `Rあ`) |
| `C·` | No Chordis host-sync keyboards connected |
| `C⏸` | Paused (`BYE` sent; keyboard operates in manual mode) |
| `C!` | Protocol version mismatch (e.g. legacy v1–v3 firmware) or stale BLE HID Report Map cache (8B/20B; forget & re-pair Bluetooth) |

## Configuration (`~/.config/chordis-bridge/config.toml`)

`chordis-bridge` maps each macOS Input Source ID to a numeric protocol ID (`0..=254`). Any active OS input source not listed in `slots` is reported as `0xFF` (unmapped).

- **Auto-generation**: When `[[input_sources.slots]]` is omitted, `chordis-bridge` automatically enumerates all enabled & selectable macOS keyboard input sources at runtime (and follows macOS System Settings changes).
  - Auto-assigned order (language-agnostic, no sources dropped):
    1. OS primary ASCII-capable input source (`TISCopyCurrentASCIICapableKeyboardInputSource`)
    2. Representative sources in OS preferred-language order (`Locale.preferredLanguages`)
    3. All remaining enabled & selectable sources sorted by OS `source_id`
- **Pinning & reordering IDs**: Because macOS does not define a canonical order for all input sources, generate `config.toml` with `--write-config` (or **Generate Config from Input Sources** / **Open Config File...** in the menu bar) and edit `id` values to match your keyboard keymap/firmware:

```toml
disable_chord_layer = false

# Optional: automatically switch connected keyboards to a matching profile
# (accepts either a numeric profile-id like `profile = 0` or a DT label string).
# profile = "Mac Naginata"

[[input_sources.slots]]
id = 0
badge = "A"
source_id = "com.apple.keylayout.ABC" # ABC

[[input_sources.slots]]
id = 1
badge = "あ"
source_id = "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese" # ひらがな

[[input_sources.slots]]
id = 2
badge = "ア"
source_id = "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana" # カタカナ

[[input_sources.slots]]
id = 3
badge = "한"
source_id = "com.apple.inputmethod.Korean.2SetKorean" # 2-Set Korean
```

Optionally, `match_ids = [...]` can be added to any slot if you want multiple macOS Input Source IDs to report the same numeric ID.

## Firmware Setup Notes

- **Chordis keyboards (`CONFIG_ZMK_BEHAVIOR_CHORDIS=y`)**: Enable the `chordis-host-sync-hid` snippet (protocol v4) on the central build and map numeric source IDs (`0..=254`) and profiles (`zmk,chord-input-profile`) as needed.
- **BLE GATT / Report Map cache on macOS**: For already-paired BLE keyboards, macOS caches the BLE GATT database and HID Report Map persistently. After enabling `chordis-host-sync-hid` for the first time — or upgrading from legacy 8-byte v1–v3 firmware to 20-byte v4 firmware — **Forget This Device** in **System Settings → Bluetooth**, clear the bond on the keyboard (`&bt BT_CLR`), and re-pair (toggling Bluetooth OFF/ON alone may leave the old 8-byte Report Map cached, which `chordis-bridge` detects and reports as `C!` / `stale BLE HID cache`).

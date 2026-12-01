# chordis-bridge

Host OS input source synchronization helper for [zmk-chord-input-system](https://github.com/matoi/zmk-chord-input-system) (Chordis).

Monitors host OS keyboard input sources (read-only, no Accessibility or Input Monitoring permissions required) and notifies Chordis ZMK keyboards over a vendor-defined Raw HID interface (Usage Page `0xFF9C`, Usage `0x01`, 8-byte Input/Output reports, USB + BLE) using the minimal bidirectional protocol (**v3**, numeric input source IDs `0..=254` plus `0xFF` for unmapped sources, on-demand liveness probes, and bidirectional `&cdis_layer` mode sync).

## Requirements

- **Runtime**: macOS 13+ (recommended for **System Settings → Login Items** toggle). No external runtime (such as Rust or Homebrew libraries) is required — the built binary links only against built-in macOS system frameworks.
- **Build from source**: Rust toolchain (`cargo` / `rustc`).

## Architecture

```text
chordis-bridge/
├── crates/
│   ├── protocol/      8-byte binary protocol v3 encode/decode & constants (zero dependencies)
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

## Protocol v3 Overview

`chordis-bridge` uses a minimal bidirectional protocol (`VERSION = 0x03`). Protocol v1/v2 firmware is intentionally rejected with `VersionMismatch` (`C!`).

- **Host → Keyboard (`CMD_SOURCE = 0x02`)**:
  - `byte 4`: `source_id` (`0..=254` = configured/auto-generated slot ID, `0xFF` = unmapped OS input source)
  - `byte 5`: `flags` (`bit 0` = `REQ_FLAG_SUPPRESS_LAYER`)
- **Keyboard → Host (`RSP_ACK = 0x01`, `RSP_EVT = 0x02`)**:
  - `byte 4`: keyboard's current `source_id`
  - `byte 5`: `flags` (`ME`, `PT_WORD`, `PENDING_OFF`, `LAYER_SUPPRESSED`, `SOURCE_REGISTERED`, `NO_SOURCE_LAYERS`, `SYNC_REQ`, `LAYER_MODE_CHANGED`)
  - `byte 6`: `sender` (`USB` / `BLE#n`)
  - `byte 7`: `active_layer` (`0` = default layer, `1..=254` = active non-default source layer)
  - Unsolicited `RSP_EVT` reports let keyboards mirror standalone `&cdis_layer` toggles to the menu bar UI (`LAYER_MODE_CHANGED`) and run on-demand liveness probes (`SYNC_REQ`) for automatic fallback if the bridge exits abnormally.

Input source switching itself stays on the OS/keyboard side (standard HID keys such as `LANG1`/`LANG2`, OS shortcuts, or IME shortcuts); `chordis-bridge` never switches OS input sources itself and only observes and broadcasts the resolved numeric ID.

## Install via Homebrew (macOS, Recommended)

```bash
brew install matoi/tap/chordis-bridge
```

This builds `chordis-bridge` from source locally (no Gatekeeper warning, no TCC permissions needed) and packages `ChordisBridge.app` alongside the `chordis-bridge` CLI.

Link the app bundle into `~/Applications` (stays up to date across `brew upgrade`) and launch it:

```bash
mkdir -p ~/Applications
ln -sfn "$(brew --prefix)/opt/chordis-bridge/ChordisBridge.app" ~/Applications/ChordisBridge.app
open ~/Applications/ChordisBridge.app
```

Enable **Launch at Login** from the menu bar icon (registers `ChordisBridge.app` as a native macOS Login Item via `SMAppService.mainApp`, without `brew services` or a `LaunchAgents` daemon plist).

Useful commands:

```bash
# Tail logs (written automatically when launched as ChordisBridge.app)
tail -f ~/Library/Logs/chordis-bridge.log

# Upgrade (relaunch the app after upgrading)
brew upgrade chordis-bridge
```

> **Migrating from legacy `brew services`**: Run `brew services stop chordis-bridge && rm -f ~/Library/LaunchAgents/sh.brew.chordis-bridge.plist` once before switching to `ChordisBridge.app` and Login Items.
> **Migrating from `scripts/install-launchagent.sh`**: Run `./scripts/uninstall-launchagent.sh --remove-bin` first.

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
- **Switch layout mode**: Toggling **Disable Chord Input Layer (Use Default Layout)** in the menu bar immediately applies to connected keyboards for the current session without modifying `~/.config/chordis-bridge/config.toml`. To change the startup default, edit `disable_chord_layer` in `config.toml` (and choose **Reload Config** if needed).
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
| `C!` | Protocol version mismatch on a connected keyboard (including v1 firmware) |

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

- **Chordis keyboards (`CONFIG_ZMK_BEHAVIOR_CHORDIS=y`)**: Enable the `chordis-host-sync-hid` snippet (protocol v2) on the central build and map numeric source IDs (`0..=254`) to layers/behaviors as needed.
- **BLE GATT cache on macOS**: For already-paired BLE keyboards, toggle Bluetooth OFF/ON (or re-pair once) after flashing so macOS discovers the second HIDS (`0xFF9C`).

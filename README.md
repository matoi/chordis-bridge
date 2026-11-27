# chordis-bridge

Host OS IME synchronization helper for [zmk-chord-input-system](https://github.com/matoi/zmk-chord-input-system) (Chordis).

Monitors host OS IME state and notifies Chordis ZMK keyboards over a vendor-defined Raw HID interface (Usage Page `0xFF9C`, Usage `0x01`, 8-byte Input/Output reports, USB + BLE) using the unidirectional S2 protocol.

## Requirements

- **Runtime**: macOS 13+ (recommended for **System Settings → Login Items** toggle). No external runtime (such as Rust or Homebrew libraries) is required — the built binary links only against built-in macOS system frameworks.
- **Build from source**: Rust toolchain (`cargo` / `rustc`).

## Architecture

```text
chordis-bridge/
├── crates/
│   ├── protocol/      8-byte binary protocol encode/decode & constants (zero dependencies)
│   └── core/          Multi-keyboard session coordinator, coalescing, macOS IME classifier, TOML config
├── app/
│   └── src/
│       ├── transport/     OS HID adapter (macOS: IOKit.hid / IOHIDManager on main CFRunLoop)
│       ├── ime/           OS IME observer (macOS: Carbon TIS + distributed notifications + NSWorkspace)
│       ├── launch_agent.rs macOS LaunchAgent plist manager
│       └── ui/            Menu bar / tray app (macOS: native NSStatusBar + --headless mode)
└── scripts/
    ├── install-launchagent.sh     Build, install ~/.local/bin/chordis-bridge, register & start LaunchAgent
    └── uninstall-launchagent.sh   Stop and remove LaunchAgent (optionally remove binary)
```

## Install via Homebrew (macOS, Recommended)

```bash
brew install matoi/tap/chordis-bridge
```

Start as a login background service (shows the menu bar icon and starts automatically at login):

```bash
brew services start chordis-bridge
```

Useful commands:

```bash
# Check service status / restart / stop
brew services list
brew services restart chordis-bridge
brew services stop chordis-bridge

# Tail logs
tail -f "$(brew --prefix)/var/log/chordis-bridge.log"

# Upgrade
brew upgrade chordis-bridge && brew services restart chordis-bridge
```

> **Migrating from `scripts/install-launchagent.sh`**: Stop and remove the manual LaunchAgent first (`./scripts/uninstall-launchagent.sh --remove-bin`) before running `brew services start chordis-bridge`.

## Build & Run from Source (macOS)

```bash
# Run unit tests (protocol + core + app)
cargo test --workspace

# Build release binary
cargo build --release

# Run as macOS menu bar app (no Dock icon)
./target/release/chordis-bridge

# Run in terminal with verbose protocol/IME logging (useful for hardware testing)
./target/release/chordis-bridge --headless --debug
```

### CLI Options

| Option | Description |
| --- | --- |
| `--headless` | Run without menu bar UI (terminal daemon mode) |
| `--debug`, `-v` | Print verbose protocol and IME events to stderr |
| `--enable-chord-layer` | Start with Chord Input layer enabled (overrides `config.toml`) |
| `--disable-chord-layer` | Start with Chord Input layer disabled / default layout (overrides `config.toml`) |
| `--config <PATH>` | Custom config file path (default: `~/.config/chordis-bridge/config.toml`) |
| `--log-file <PATH>` | Write timestamped logs (`YYYY-MM-DD HH:MM:SS.mmm`) to `PATH` with automatic rotation |
| `--log-max-bytes <N>` | Rotate log file after `N` bytes (default: `1048576` = 1 MiB, keeps 1 backup `.1`) |
| `--version`, `-V` | Show version information |

> **Single-instance guard**: `chordis-bridge` holds an advisory `flock` lock (`~/Library/Caches/chordis-bridge/chordis-bridge.lock`). Starting a second instance while one is already running exits cleanly with an error message showing the active PID.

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
| `Cあ` | Keyboard(s) ready, Chordis mode, IME ON (kana) |
| `CA` | Keyboard(s) ready, Chordis mode, IME OFF (ASCII) |
| `Rあ` | Keyboard(s) ready, default layout mode (`SUPPRESS_LAYER`), IME ON (kana) |
| `RA` | Keyboard(s) ready, default layout mode (`SUPPRESS_LAYER`), IME OFF (ASCII) |
| `C·` | No Chordis host-sync keyboards connected |
| `C⏸` | Paused (`BYE` sent; keyboard operates in manual mode) |
| `C!` | Protocol version mismatch on a connected keyboard |

## Configuration (`~/.config/chordis-bridge/config.toml`)

Use **Copy Current Input Source ID** from the menu bar to inspect the exact macOS Input Source ID (for Google Japanese Input, azooKey, Kawasemi, ATOK, etc.) and override whether IME is treated as ON (`true`) or OFF (`false`):

```toml
disable_chord_layer = false

[input_sources.overrides]
"com.google.inputmethod.Japanese.base" = true
"com.google.inputmethod.Japanese.Roman" = false
```

## Firmware Setup Notes

- **Chordis keyboards (`CONFIG_ZMK_BEHAVIOR_CHORDIS=y`)**: Enable the `chordis-host-sync-hid` snippet (or `CONFIG_ZMK_CHORDIS_HOST_SYNC=y`) on the central build and set `chord-input-layer = <...>;` on `&cdis_config`.
- **Normal-layout keyboards (`CONFIG_ZMK_BEHAVIOR_CHORDIS=n`)**: Enable `chordis-host-sync-hid` without `chord-input-layer` to receive true IME state sync, default-layer `auto-off-keys`, and `zmk_chordis_ime_state_changed` events.
- **BLE GATT cache on macOS**: For already-paired BLE keyboards, toggle Bluetooth OFF/ON (or re-pair once) after flashing so macOS discovers the second HIDS (`0xFF9C`).

# chordis-bridge

Host OS IME synchronization helper for [zmk-chord-input-system](https://github.com/matoi/zmk-chord-input-system) (Chordis).

Monitors host OS IME state and notifies Chordis ZMK keyboards over a vendor-defined Raw HID interface (Usage Page `0xFF9C`, Usage `0x01`, 8-byte Input/Output reports, USB + BLE) using the unidirectional S2 protocol.

## Architecture

```text
chordis-bridge/
├── crates/
│   ├── protocol/    8-byte binary protocol encode/decode & constants (zero dependencies)
│   └── core/        Multi-keyboard session coordinator, coalescing, macOS IME classifier, TOML config
└── app/
    ├── transport/   OS HID adapter (macOS: IOKit.hid / IOHIDManager on main CFRunLoop)
    ├── ime/         OS IME observer (macOS: Carbon TIS + distributed notifications + NSWorkspace)
    └── ui/          Menu bar / tray app (macOS: native NSStatusBar + --headless mode)
```

## Build & Run (macOS)

```bash
# Run unit tests (protocol + core)
cargo test --workspace

# Build release binary
cargo build --release

# Run as macOS menu bar app (no Dock icon)
./target/release/chordis-bridge

# Start with Chord Input layer disabled (normal QWERTY/Romaji layout)
./target/release/chordis-bridge --disable-chord-layer

# Start with Chord Input layer enabled (overrides disable_chord_layer = true in config.toml)
./target/release/chordis-bridge --enable-chord-layer

# Run in terminal with verbose protocol/IME logging (useful for hardware testing)
./target/release/chordis-bridge --headless --debug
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

Use **Disable Chord Input Layer (Use Default Layout)** in the menu bar to temporarily keep the Chord Input layer OFF (useful when practicing or switching back to normal QWERTY Romaji input), or set `disable_chord_layer = true` as the startup default in `config.toml`.

Use **Copy Current Input Source ID** from the menu bar to inspect the exact macOS Input Source ID (for Google Japanese Input, azooKey, Kawasemi, ATOK, etc.) and override whether Chord Input should be ON (`true`) or OFF (`false`):

```toml
disable_chord_layer = false

[input_sources.overrides]
"com.google.inputmethod.Japanese.base" = true
"com.google.inputmethod.Japanese.Roman" = false
```

## Firmware Setup Notes

- Enable `chordis-host-sync-hid` snippet (or `CONFIG_ZMK_CHORDIS_HOST_SYNC=y`) and set `chord-input-layer = <...>;` on `&cdis_config` in your ZMK keymap.
- For already-paired BLE keyboards on macOS, toggle Bluetooth OFF/ON (or re-pair once) after flashing so macOS refreshes the GATT service cache and discovers the second HIDS (`0xFF9C`).

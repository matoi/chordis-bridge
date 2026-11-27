//! 8-byte fixed binary protocol for Chordis Host IME Sync (S2 unidirectional model).
//!
//! Matches `include/zmk-chordis/host_sync.h` in `zmk-chord-input-system` byte-for-byte.

use core::fmt;

pub const REPORT_SIZE: usize = 8;

pub const USAGE_PAGE: u16 = 0xFF9C;
pub const USAGE: u16 = 0x01;

pub const MAGIC: [u8; 2] = [0x43, 0x53]; // "CS"
pub const VERSION: u8 = 0x01;

pub const CMD_QUERY: u8 = 0x01;
pub const CMD_IME: u8 = 0x02;
pub const CMD_BYE: u8 = 0x03;

/// Host -> Keyboard `IME` request flags (byte 5).
pub const REQ_FLAG_SUPPRESS_LAYER: u8 = 1 << 0;

pub const RSP_ACK: u8 = 0x01;
pub const RSP_ERR: u8 = 0xFF;

pub const FLAG_ME: u8 = 1 << 0;
pub const FLAG_PT_WORD: u8 = 1 << 1;
pub const FLAG_PENDING_OFF: u8 = 1 << 2;
pub const FLAG_IME_ON: u8 = 1 << 3;
pub const FLAG_LAYER_SUPPRESSED: u8 = 1 << 4;

pub const ERR_BAD_HEADER: u8 = 0x01;
pub const ERR_BAD_CMD: u8 = 0x02;
pub const ERR_BUSY: u8 = 0x03;

pub const SENDER_USB: u8 = 0x00;
pub const SENDER_BLE_BASE: u8 = 0x10;
pub const SENDER_BLE_MAX: u8 = 0x1F;
pub const SENDER_UNKNOWN: u8 = 0xFF;

/// Host -> Keyboard command (8-byte Output Report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Read-only handshake and status probe. Does not mark helper_known.
    Query,
    /// Host IME state notification (`on`: true OS IME state; `suppress_layer`:
    /// sync `ime_on` without activating the keyboard's Chord Input layer).
    Ime { on: bool, suppress_layer: bool },
    /// Graceful helper exit or pause notification.
    Bye,
}

impl Command {
    /// Encode this command into an 8-byte HID Output Report.
    pub fn encode(self) -> [u8; REPORT_SIZE] {
        let (cmd_type, state, flags) = match self {
            Command::Query => (CMD_QUERY, 0x00, 0x00),
            Command::Ime { on, suppress_layer } => (
                CMD_IME,
                u8::from(on),
                if suppress_layer {
                    REQ_FLAG_SUPPRESS_LAYER
                } else {
                    0x00
                },
            ),
            Command::Bye => (CMD_BYE, 0x00, 0x00),
        };
        [MAGIC[0], MAGIC[1], VERSION, cmd_type, state, flags, 0x00, 0x00]
    }
}

/// Bit flags carried in byte 5 of an `ACK` response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AckFlags {
    /// Whether the sender endpoint is currently the keyboard's active output endpoint.
    pub me: bool,
    /// Whether `&cdis_pt_word` is currently active on the keyboard.
    pub pt_word: bool,
    /// Whether a deferred OFF is pending on the keyboard.
    pub pending_off: bool,
    /// Keyboard's active logical host IME state (true = kana/ON).
    pub ime_on: bool,
    /// Whether Chord Input layer activation is currently suppressed (or layer-less build).
    pub layer_suppressed: bool,
    /// Raw byte value for diagnostics.
    pub raw: u8,
}

impl AckFlags {
    pub fn from_byte(raw: u8) -> Self {
        Self {
            me: (raw & FLAG_ME) != 0,
            pt_word: (raw & FLAG_PT_WORD) != 0,
            pending_off: (raw & FLAG_PENDING_OFF) != 0,
            ime_on: (raw & FLAG_IME_ON) != 0,
            layer_suppressed: (raw & FLAG_LAYER_SUPPRESSED) != 0,
            raw,
        }
    }
}

/// Error codes carried in byte 5 of an `ERR` response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrCode {
    BadHeaderOrVersion,
    BadCommand,
    Busy,
    Other(u8),
}

impl ErrCode {
    pub fn from_byte(raw: u8) -> Self {
        match raw {
            ERR_BAD_HEADER => Self::BadHeaderOrVersion,
            ERR_BAD_CMD => Self::BadCommand,
            ERR_BUSY => Self::Busy,
            other => Self::Other(other),
        }
    }
}

impl fmt::Display for ErrCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadHeaderOrVersion => write!(f, "bad header/version"),
            Self::BadCommand => write!(f, "bad command"),
            Self::Busy => write!(f, "busy"),
            Self::Other(code) => write!(f, "error(0x{code:02X})"),
        }
    }
}

/// Sender transport/profile reported by the keyboard in byte 6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    Usb,
    Ble(u8),
    Unknown,
    Other(u8),
}

impl Sender {
    pub fn from_byte(raw: u8) -> Self {
        match raw {
            SENDER_USB => Self::Usb,
            SENDER_BLE_BASE..=SENDER_BLE_MAX => Self::Ble(raw - SENDER_BLE_BASE),
            SENDER_UNKNOWN => Self::Unknown,
            other => Self::Other(other),
        }
    }
}

impl fmt::Display for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usb => write!(f, "USB"),
            Self::Ble(idx) => write!(f, "BLE#{idx}"),
            Self::Unknown => write!(f, "unknown"),
            Self::Other(raw) => write!(f, "0x{raw:02X}"),
        }
    }
}

/// Decoded `ACK` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ack {
    pub version: u8,
    pub state_on: bool,
    pub flags: AckFlags,
    pub sender: Sender,
}

/// Decoded `ERR` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrResponse {
    pub version: u8,
    pub state_on: bool,
    pub code: ErrCode,
    pub sender: Sender,
}

/// Keyboard -> Host response (8-byte Input Report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    Ack(Ack),
    Err(ErrResponse),
}

/// Failures when decoding an incoming HID Input Report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    InvalidLength(usize),
    BadMagic([u8; 2]),
    UnsupportedVersion(u8),
    UnknownResponseType(u8),
    InvalidStateByte(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength(len) => write!(f, "invalid report length: {len}"),
            Self::BadMagic(m) => write!(f, "bad magic: {:02X} {:02X}", m[0], m[1]),
            Self::UnsupportedVersion(v) => write!(f, "unsupported protocol version: {v}"),
            Self::UnknownResponseType(t) => write!(f, "unknown response type: 0x{t:02X}"),
            Self::InvalidStateByte(s) => write!(f, "invalid state byte: 0x{s:02X}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decode an 8-byte Keyboard -> Host Input Report.
///
/// Accepts either an exact 8-byte report or a 9-byte report prefixed with Report ID `0x00`
/// (some OS HID stacks include a leading zero Report ID byte).
pub fn decode_response(raw: &[u8]) -> Result<Response, DecodeError> {
    let bytes: &[u8; REPORT_SIZE] = match raw.len() {
        REPORT_SIZE => raw.try_into().unwrap(),
        len if len == REPORT_SIZE + 1 && raw[0] == 0x00 => raw[1..].try_into().unwrap(),
        len => return Err(DecodeError::InvalidLength(len)),
    };

    if bytes[0] != MAGIC[0] || bytes[1] != MAGIC[1] {
        return Err(DecodeError::BadMagic([bytes[0], bytes[1]]));
    }

    let version = bytes[2];
    let rsp_type = bytes[3];
    let state_on = match bytes[4] {
        0x00 => false,
        0x01 => true,
        other => return Err(DecodeError::InvalidStateByte(other)),
    };
    let detail = bytes[5];
    let sender = Sender::from_byte(bytes[6]);

    // Allow ERR(BadHeaderOrVersion) to decode even if the firmware reports a different version.
    if rsp_type == RSP_ERR {
        return Ok(Response::Err(ErrResponse {
            version,
            state_on,
            code: ErrCode::from_byte(detail),
            sender,
        }));
    }

    if version != VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }

    match rsp_type {
        RSP_ACK => Ok(Response::Ack(Ack {
            version,
            state_on,
            flags: AckFlags::from_byte(detail),
            sender,
        })),
        other => Err(DecodeError::UnknownResponseType(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_commands_match_firmware_spec() {
        assert_eq!(
            Command::Query.encode(),
            [0x43, 0x53, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            Command::Ime {
                on: false,
                suppress_layer: false
            }
            .encode(),
            [0x43, 0x53, 0x01, 0x02, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            Command::Ime {
                on: true,
                suppress_layer: false
            }
            .encode(),
            [0x43, 0x53, 0x01, 0x02, 0x01, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            Command::Ime {
                on: true,
                suppress_layer: true
            }
            .encode(),
            [0x43, 0x53, 0x01, 0x02, 0x01, 0x01, 0x00, 0x00]
        );
        assert_eq!(
            Command::Bye.encode(),
            [0x43, 0x53, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn decode_ack_usb_and_ble_flags() {
        let raw = [0x43, 0x53, 0x01, 0x01, 0x01, 0x1D, 0x12, 0x00];
        let rsp = decode_response(&raw).expect("valid ack");
        assert_eq!(
            rsp,
            Response::Ack(Ack {
                version: 1,
                state_on: true,
                flags: AckFlags {
                    me: true,
                    pt_word: false,
                    pending_off: true,
                    ime_on: true,
                    layer_suppressed: true,
                    raw: 0x1D,
                },
                sender: Sender::Ble(2),
            })
        );
    }

    #[test]
    fn decode_ack_with_leading_zero_report_id() {
        let raw = [0x00, 0x43, 0x53, 0x01, 0x01, 0x00, 0x0B, 0x00, 0x00];
        let rsp = decode_response(&raw).expect("valid ack with report id 0");
        assert_eq!(
            rsp,
            Response::Ack(Ack {
                version: 1,
                state_on: false,
                flags: AckFlags {
                    me: true,
                    pt_word: true,
                    pending_off: false,
                    ime_on: true,
                    layer_suppressed: false,
                    raw: 0x0B,
                },
                sender: Sender::Usb,
            })
        );
    }

    #[test]
    fn decode_err_responses_including_version_mismatch() {
        let raw = [0x43, 0x53, 0x02, 0xFF, 0x00, 0x01, 0xFF, 0x00];
        let rsp = decode_response(&raw).expect("err should decode across versions");
        assert_eq!(
            rsp,
            Response::Err(ErrResponse {
                version: 2,
                state_on: false,
                code: ErrCode::BadHeaderOrVersion,
                sender: Sender::Unknown,
            })
        );
    }

    #[test]
    fn decode_rejects_malformed_reports() {
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x01]),
            Err(DecodeError::InvalidLength(3))
        );
        assert_eq!(
            decode_response(&[0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]),
            Err(DecodeError::BadMagic([0x00, 0x00]))
        );
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x02, 0x01, 0x00, 0x00, 0x00, 0x00]),
            Err(DecodeError::UnsupportedVersion(2))
        );
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x01, 0x09, 0x00, 0x00, 0x00, 0x00]),
            Err(DecodeError::UnknownResponseType(0x09))
        );
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x01, 0x01, 0x02, 0x00, 0x00, 0x00]),
            Err(DecodeError::InvalidStateByte(0x02))
        );
    }
}

//! 8-byte fixed binary protocol for Chordis Host Input Source Sync (v3, minimal bidirectional model).
//!
//! Host -> Keyboard carries a compact numeric `source_id` (`0..=254`, or `0xFF` for unmapped)
//! mapped on the host from OS input sources, plus request flags (`SUPPRESS_LAYER`).
//! Keyboard -> Host carries `ACK` / `ERR` replies plus unsolicited `EVT` notifications
//! (`SYNC_REQ` for on-demand bridge liveness probing and `LAYER_MODE_CHANGED` for mirroring
//! standalone `&cdis_layer` toggles).
//! Protocol v1/v2 firmware is intentionally rejected via `VERSION = 0x03` (`VersionMismatch`).

use core::fmt;

pub const REPORT_SIZE: usize = 8;

pub const USAGE_PAGE: u16 = 0xFF9C;
pub const USAGE: u16 = 0x01;

pub const MAGIC: [u8; 2] = [0x43, 0x53]; // "CS"
pub const VERSION: u8 = 0x03;

/// Reserved `source_id` indicating the active OS input source is not mapped to any slot.
pub const SOURCE_ID_UNMAPPED: u8 = 0xFF;

pub const CMD_QUERY: u8 = 0x01;
pub const CMD_SOURCE: u8 = 0x02;
pub const CMD_BYE: u8 = 0x03;

/// Host -> Keyboard `SOURCE` request flags (byte 5).
pub const REQ_FLAG_SUPPRESS_LAYER: u8 = 1 << 0;

pub const RSP_ACK: u8 = 0x01;
pub const RSP_EVT: u8 = 0x02;
pub const RSP_ERR: u8 = 0xFF;

/// Keyboard -> Host `ACK` / `EVT` shared flags (byte 5).
pub const FLAG_ME: u8 = 1 << 0;
pub const FLAG_PT_WORD: u8 = 1 << 1;
pub const FLAG_PENDING_OFF: u8 = 1 << 2;
pub const FLAG_LAYER_SUPPRESSED: u8 = 1 << 3;
pub const FLAG_SOURCE_REGISTERED: u8 = 1 << 4;
pub const FLAG_NO_SOURCE_LAYERS: u8 = 1 << 5;
pub const FLAG_SYNC_REQ: u8 = 1 << 6;
pub const FLAG_LAYER_MODE_CHANGED: u8 = 1 << 7;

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
    /// Read-only handshake and status probe. Does not mark `helper_known`.
    Query,
    /// Host input source notification (`source_id`: `0..=254` or `SOURCE_ID_UNMAPPED`;
    /// `suppress_layer`: sync `source_id` without activating chord/language layers).
    Source {
        source_id: u8,
        suppress_layer: bool,
    },
    /// Graceful helper exit or pause notification.
    Bye,
}

impl Command {
    /// Encode this command into an 8-byte HID Output Report.
    pub fn encode(self) -> [u8; REPORT_SIZE] {
        let (cmd_type, source_id, flags) = match self {
            Command::Query => (CMD_QUERY, 0x00, 0x00),
            Command::Source {
                source_id,
                suppress_layer,
            } => (
                CMD_SOURCE,
                source_id,
                if suppress_layer {
                    REQ_FLAG_SUPPRESS_LAYER
                } else {
                    0x00
                },
            ),
            Command::Bye => (CMD_BYE, 0x00, 0x00),
        };
        [MAGIC[0], MAGIC[1], VERSION, cmd_type, source_id, flags, 0x00, 0x00]
    }
}

/// Bit flags carried in byte 5 of an `ACK` or `EVT` report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AckFlags {
    /// Whether the sender endpoint is currently the keyboard's active output endpoint.
    pub me: bool,
    /// Whether `&cdis_pt_word` is currently active on the keyboard.
    pub pt_word: bool,
    /// Whether a deferred OFF/source transition is pending on the keyboard.
    pub pending_off: bool,
    /// Whether Chord Input layer activation is currently suppressed (or layer-less build).
    pub layer_suppressed: bool,
    /// Whether the reported `source_id` is registered on the keyboard (`0` is always treated as registered).
    pub source_registered: bool,
    /// Whether the active profile on the keyboard has zero non-default `zmk,chord-input-source` layers configured.
    pub no_source_layers: bool,
    /// `EVT` only: keyboard requests an unconditional `SOURCE` reply (on-demand liveness probe).
    pub sync_req: bool,
    /// `EVT` only: keyboard locally changed `layer_suppressed` via `&cdis_layer`.
    pub layer_mode_changed: bool,
    /// Raw byte value for diagnostics.
    pub raw: u8,
}

impl AckFlags {
    pub fn from_byte(raw: u8) -> Self {
        Self {
            me: (raw & FLAG_ME) != 0,
            pt_word: (raw & FLAG_PT_WORD) != 0,
            pending_off: (raw & FLAG_PENDING_OFF) != 0,
            layer_suppressed: (raw & FLAG_LAYER_SUPPRESSED) != 0,
            source_registered: (raw & FLAG_SOURCE_REGISTERED) != 0,
            no_source_layers: (raw & FLAG_NO_SOURCE_LAYERS) != 0,
            sync_req: (raw & FLAG_SYNC_REQ) != 0,
            layer_mode_changed: (raw & FLAG_LAYER_MODE_CHANGED) != 0,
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
    /// Keyboard's current logical input source ID (`0..=254`, or `SOURCE_ID_UNMAPPED`).
    pub source_id: u8,
    pub flags: AckFlags,
    pub sender: Sender,
    /// Currently active non-default source layer index on the keyboard (`0` = default layer).
    pub active_layer: u8,
}

/// Decoded `ERR` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrResponse {
    pub version: u8,
    pub source_id: u8,
    pub code: ErrCode,
    pub sender: Sender,
}

/// Keyboard -> Host report (8-byte Input Report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    Ack(Ack),
    Evt(Ack),
    Err(ErrResponse),
}

/// Failures when decoding an incoming HID Input Report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    InvalidLength(usize),
    BadMagic([u8; 2]),
    UnsupportedVersion(u8),
    UnknownResponseType(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength(len) => write!(f, "invalid report length: {len}"),
            Self::BadMagic(m) => write!(f, "bad magic: {:02X} {:02X}", m[0], m[1]),
            Self::UnsupportedVersion(v) => write!(f, "unsupported protocol version: {v}"),
            Self::UnknownResponseType(t) => write!(f, "unknown response type: 0x{t:02X}"),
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
    let source_id = bytes[4];
    let detail = bytes[5];
    let sender = Sender::from_byte(bytes[6]);
    let active_layer = bytes[7];

    // Allow ERR(BadHeaderOrVersion) to decode even if the firmware reports a different version (e.g. v1).
    if rsp_type == RSP_ERR {
        return Ok(Response::Err(ErrResponse {
            version,
            source_id,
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
            source_id,
            flags: AckFlags::from_byte(detail),
            sender,
            active_layer,
        })),
        RSP_EVT => Ok(Response::Evt(Ack {
            version,
            source_id,
            flags: AckFlags::from_byte(detail),
            sender,
            active_layer,
        })),
        other => Err(DecodeError::UnknownResponseType(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_commands_match_v3_spec() {
        assert_eq!(
            Command::Query.encode(),
            [0x43, 0x53, 0x03, 0x01, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            Command::Source {
                source_id: 0,
                suppress_layer: false,
            }
            .encode(),
            [0x43, 0x53, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            Command::Source {
                source_id: 2,
                suppress_layer: false,
            }
            .encode(),
            [0x43, 0x53, 0x03, 0x02, 0x02, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            Command::Source {
                source_id: SOURCE_ID_UNMAPPED,
                suppress_layer: true,
            }
            .encode(),
            [0x43, 0x53, 0x03, 0x02, 0xFF, 0x01, 0x00, 0x00]
        );
        assert_eq!(
            Command::Bye.encode(),
            [0x43, 0x53, 0x03, 0x03, 0x00, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn decode_ack_and_evt_usb_and_ble_flags() {
        let raw = [0x43, 0x53, 0x03, 0x01, 0x03, 0x1D, 0x12, 0x02];
        let rsp = decode_response(&raw).expect("valid ack");
        assert_eq!(
            rsp,
            Response::Ack(Ack {
                version: 3,
                source_id: 3,
                flags: AckFlags {
                    me: true,
                    pt_word: false,
                    pending_off: true,
                    layer_suppressed: true,
                    source_registered: true,
                    no_source_layers: false,
                    sync_req: false,
                    layer_mode_changed: false,
                    raw: 0x1D,
                },
                sender: Sender::Ble(2),
                active_layer: 2,
            })
        );

        let evt_raw = [0x43, 0x53, 0x03, 0x02, 0x01, 0xD9, 0x00, 0x00];
        let evt = decode_response(&evt_raw).expect("valid evt");
        assert_eq!(
            evt,
            Response::Evt(Ack {
                version: 3,
                source_id: 1,
                flags: AckFlags {
                    me: true,
                    pt_word: false,
                    pending_off: false,
                    layer_suppressed: true,
                    source_registered: true,
                    no_source_layers: false,
                    sync_req: true,
                    layer_mode_changed: true,
                    raw: 0xD9,
                },
                sender: Sender::Usb,
                active_layer: 0,
            })
        );
    }

    #[test]
    fn decode_ack_with_leading_zero_report_id_and_unmapped_source() {
        let raw = [0x00, 0x43, 0x53, 0x03, 0x01, 0xFF, 0x23, 0x00, 0x00];
        let rsp = decode_response(&raw).expect("valid ack with report id 0");
        assert_eq!(
            rsp,
            Response::Ack(Ack {
                version: 3,
                source_id: SOURCE_ID_UNMAPPED,
                flags: AckFlags {
                    me: true,
                    pt_word: true,
                    pending_off: false,
                    layer_suppressed: false,
                    source_registered: false,
                    no_source_layers: true,
                    sync_req: false,
                    layer_mode_changed: false,
                    raw: 0x23,
                },
                sender: Sender::Usb,
                active_layer: 0,
            })
        );
    }

    #[test]
    fn decode_err_responses_including_v1_v2_mismatch() {
        let raw = [0x43, 0x53, 0x02, 0xFF, 0x00, 0x01, 0xFF, 0x00];
        let rsp = decode_response(&raw).expect("err should decode across versions");
        assert_eq!(
            rsp,
            Response::Err(ErrResponse {
                version: 2,
                source_id: 0,
                code: ErrCode::BadHeaderOrVersion,
                sender: Sender::Unknown,
            })
        );
    }

    #[test]
    fn decode_rejects_malformed_and_v1_v2_ack_reports() {
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x03]),
            Err(DecodeError::InvalidLength(3))
        );
        assert_eq!(
            decode_response(&[0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x00, 0x00]),
            Err(DecodeError::BadMagic([0x00, 0x00]))
        );
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]),
            Err(DecodeError::UnsupportedVersion(1))
        );
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x02, 0x01, 0x00, 0x00, 0x00, 0x00]),
            Err(DecodeError::UnsupportedVersion(2))
        );
        assert_eq!(
            decode_response(&[0x43, 0x53, 0x03, 0x09, 0x00, 0x00, 0x00, 0x00]),
            Err(DecodeError::UnknownResponseType(0x09))
        );
    }
}

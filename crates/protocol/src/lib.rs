//! 20-byte fixed binary protocol for Chordis Host Input Source Sync (v4, minimal bidirectional model).
//!
//! Host -> Keyboard carries:
//! - `QUERY` (read-only handshake)
//! - `SOURCE` (numeric `source_id` `0..=254` or `0xFF` + `SUPPRESS_LAYER` flag)
//! - `BYE` (graceful pause/exit)
//! - `SET_PROFILE` (dynamic per-endpoint profile selection `0..=254` or `0xFF` reset)
//! - `GET_PROFILE` (read-only profile metadata & chunked UTF-8 label query)
//!
//! Keyboard -> Host carries `ACK`, unsolicited `EVT` (`SYNC_REQ`, `LAYER_MODE_CHANGED`,
//! `PROFILE_CHANGED`), `RSP_PROFILE` (profile metadata & 12-byte label chunk), and `ERR`.
//! Legacy v1–v3 firmware is intentionally rejected via `VERSION = 0x04` (`VersionMismatch`).

use core::fmt;

pub const REPORT_SIZE: usize = 20;

pub const USAGE_PAGE: u16 = 0xFF9C;
pub const USAGE: u16 = 0x01;

pub const MAGIC: [u8; 2] = [0x43, 0x53]; // "CS"
pub const VERSION: u8 = 0x04;

/// Reserved `source_id` indicating the active OS input source is not mapped to any slot.
pub const SOURCE_ID_UNMAPPED: u8 = 0xFF;

/// Reserved `profile_id` indicating "no profile" (in responses) or "reset to DT default" (in `SET_PROFILE`).
pub const PROFILE_ID_NONE: u8 = 0xFF;

/// Maximum UTF-8 label bytes carried in one `RSP_PROFILE` report, and maximum chunk count.
pub const PROFILE_CHUNK_SIZE: usize = 12;
pub const PROFILE_MAX_CHUNKS: u8 = 2;

pub const CMD_QUERY: u8 = 0x01;
pub const CMD_SOURCE: u8 = 0x02;
pub const CMD_BYE: u8 = 0x03;
pub const CMD_SET_PROFILE: u8 = 0x04;
pub const CMD_GET_PROFILE: u8 = 0x05;

/// Host -> Keyboard `SOURCE` request flags (byte 5).
pub const REQ_FLAG_SUPPRESS_LAYER: u8 = 1 << 0;

pub const RSP_ACK: u8 = 0x01;
pub const RSP_EVT: u8 = 0x02;
pub const RSP_PROFILE: u8 = 0x03;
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

/// Keyboard -> Host `ACK` / `EVT` extended flags (byte 10).
pub const FLAG2_PROFILE_CHANGED: u8 = 1 << 0;
pub const FLAG2_PROFILE_IS_OVERRIDE: u8 = 1 << 1;

/// Keyboard -> Host `RSP_PROFILE` flags (byte 6).
pub const PROF_FLAG_IS_DEFAULT: u8 = 1 << 0;
pub const PROF_FLAG_SUPPRESS_DEFAULT: u8 = 1 << 1;
pub const PROF_FLAG_HAS_ANY_LAYER: u8 = 1 << 2;
pub const PROF_FLAG_IS_ENDPOINT_DEFAULT: u8 = 1 << 3;
pub const PROF_FLAG_IS_ACTIVE: u8 = 1 << 4;
pub const PROF_FLAG_HAS_MORE: u8 = 1 << 5;
pub const PROF_FLAG_CHUNK_1: u8 = 1 << 6;

pub const ERR_BAD_HEADER: u8 = 0x01;
pub const ERR_BAD_CMD: u8 = 0x02;
pub const ERR_BUSY: u8 = 0x03;
pub const ERR_BAD_ARG: u8 = 0x04;

pub const SENDER_USB: u8 = 0x00;
pub const SENDER_BLE_BASE: u8 = 0x10;
pub const SENDER_BLE_MAX: u8 = 0x1F;
pub const SENDER_UNKNOWN: u8 = 0xFF;

/// Host -> Keyboard command (20-byte Output Report).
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
    /// Dynamically switch the sender endpoint slot's profile (`0..=254`, or `PROFILE_ID_NONE` to reset).
    SetProfile { profile_id: u8 },
    /// Read-only query for profile metadata and a 12-byte UTF-8 label chunk.
    GetProfile { index: u8, chunk: u8 },
}

impl Command {
    /// Encode this command into a 20-byte HID Output Report.
    pub fn encode(self) -> [u8; REPORT_SIZE] {
        let mut out = [0u8; REPORT_SIZE];
        out[0] = MAGIC[0];
        out[1] = MAGIC[1];
        out[2] = VERSION;
        let (cmd_type, arg0, arg1) = match self {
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
            Command::SetProfile { profile_id } => (CMD_SET_PROFILE, profile_id, 0x00),
            Command::GetProfile { index, chunk } => (CMD_GET_PROFILE, index, chunk),
        };
        out[3] = cmd_type;
        out[4] = arg0;
        out[5] = arg1;
        out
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

/// Extended bit flags carried in byte 10 of an `ACK` or `EVT` report (v4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AckFlags2 {
    /// `EVT` only: keyboard locally changed its profile via `&cdis_prof`.
    pub profile_changed: bool,
    /// Whether the sender endpoint slot is currently overriding its DT default profile.
    pub profile_is_override: bool,
    /// Raw byte value for diagnostics.
    pub raw: u8,
}

impl AckFlags2 {
    pub fn from_byte(raw: u8) -> Self {
        Self {
            profile_changed: (raw & FLAG2_PROFILE_CHANGED) != 0,
            profile_is_override: (raw & FLAG2_PROFILE_IS_OVERRIDE) != 0,
            raw,
        }
    }
}

/// Metadata flags carried in byte 6 of an `RSP_PROFILE` report (v4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProfileFlags {
    pub is_default: bool,
    pub suppress_layer_default: bool,
    pub has_any_layer: bool,
    pub is_endpoint_default: bool,
    pub is_active: bool,
    pub has_more: bool,
    pub chunk: u8,
    pub raw: u8,
}

impl ProfileFlags {
    pub fn from_byte(raw: u8) -> Self {
        Self {
            is_default: (raw & PROF_FLAG_IS_DEFAULT) != 0,
            suppress_layer_default: (raw & PROF_FLAG_SUPPRESS_DEFAULT) != 0,
            has_any_layer: (raw & PROF_FLAG_HAS_ANY_LAYER) != 0,
            is_endpoint_default: (raw & PROF_FLAG_IS_ENDPOINT_DEFAULT) != 0,
            is_active: (raw & PROF_FLAG_IS_ACTIVE) != 0,
            has_more: (raw & PROF_FLAG_HAS_MORE) != 0,
            chunk: if (raw & PROF_FLAG_CHUNK_1) != 0 { 1 } else { 0 },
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
    BadArg,
    Other(u8),
}

impl ErrCode {
    pub fn from_byte(raw: u8) -> Self {
        match raw {
            ERR_BAD_HEADER => Self::BadHeaderOrVersion,
            ERR_BAD_CMD => Self::BadCommand,
            ERR_BUSY => Self::Busy,
            ERR_BAD_ARG => Self::BadArg,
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
            Self::BadArg => write!(f, "bad argument"),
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

/// Decoded `ACK` / `EVT` payload (v4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ack {
    pub version: u8,
    /// Keyboard's current logical input source ID (`0..=254`, or `SOURCE_ID_UNMAPPED`).
    pub source_id: u8,
    pub flags: AckFlags,
    pub sender: Sender,
    /// Currently active non-default source layer index on the keyboard (`0` = default layer).
    pub active_layer: u8,
    /// Effective profile ID for the sender slot (`0..=254`, or `PROFILE_ID_NONE`).
    pub profile_id: u8,
    /// Total number of profiles registered on the keyboard (`0..=8`).
    pub profile_count: u8,
    /// Extended flags (`profile_changed`, `profile_is_override`).
    pub flags2: AckFlags2,
}

/// Decoded `RSP_PROFILE` payload (v4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileChunk {
    pub version: u8,
    pub index: u8,
    pub profile_id: u8,
    pub flags: ProfileFlags,
    pub chunk_len: u8,
    pub label_chunk: [u8; PROFILE_CHUNK_SIZE],
}

impl ProfileChunk {
    pub fn chunk_bytes(&self) -> &[u8] {
        let len = (self.chunk_len as usize).min(PROFILE_CHUNK_SIZE);
        &self.label_chunk[..len]
    }
}

/// Decoded `ERR` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrResponse {
    pub version: u8,
    pub source_id: u8,
    pub code: ErrCode,
    pub sender: Sender,
}

/// Keyboard -> Host report (20-byte Input Report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    Ack(Ack),
    Evt(Ack),
    Profile(ProfileChunk),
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

/// Decode a 20-byte Keyboard -> Host Input Report.
///
/// Accepts either an exact 20-byte report or a 21-byte report prefixed with Report ID `0x00`
/// (some OS HID stacks include a leading zero Report ID byte). Also accepts legacy 8-byte
/// `ERR(BadHeaderOrVersion)` frames so older v1–v3 firmware is reported as `VersionMismatch`.
pub fn decode_response(raw: &[u8]) -> Result<Response, DecodeError> {
    let payload: &[u8] = match raw.len() {
        REPORT_SIZE => raw,
        len if len == REPORT_SIZE + 1 && raw[0] == 0x00 => &raw[1..],
        // Legacy v1-v3 8-byte (or 9-byte with report id 0) ERR detection:
        8 => raw,
        9 if raw[0] == 0x00 => &raw[1..],
        len => return Err(DecodeError::InvalidLength(len)),
    };

    if payload[0] != MAGIC[0] || payload[1] != MAGIC[1] {
        return Err(DecodeError::BadMagic([payload[0], payload[1]]));
    }

    let version = payload[2];
    let rsp_type = payload[3];

    if rsp_type == RSP_ERR {
        return Ok(Response::Err(ErrResponse {
            version,
            source_id: payload[4],
            code: ErrCode::from_byte(payload[5]),
            sender: Sender::from_byte(payload[6]),
        }));
    }

    if version != VERSION {
        return Err(DecodeError::UnsupportedVersion(version));
    }
    if payload.len() != REPORT_SIZE {
        return Err(DecodeError::InvalidLength(raw.len()));
    }

    match rsp_type {
        RSP_ACK => Ok(Response::Ack(Ack {
            version,
            source_id: payload[4],
            flags: AckFlags::from_byte(payload[5]),
            sender: Sender::from_byte(payload[6]),
            active_layer: payload[7],
            profile_id: payload[8],
            profile_count: payload[9],
            flags2: AckFlags2::from_byte(payload[10]),
        })),
        RSP_EVT => Ok(Response::Evt(Ack {
            version,
            source_id: payload[4],
            flags: AckFlags::from_byte(payload[5]),
            sender: Sender::from_byte(payload[6]),
            active_layer: payload[7],
            profile_id: payload[8],
            profile_count: payload[9],
            flags2: AckFlags2::from_byte(payload[10]),
        })),
        RSP_PROFILE => {
            let mut label_chunk = [0u8; PROFILE_CHUNK_SIZE];
            label_chunk.copy_from_slice(&payload[8..8 + PROFILE_CHUNK_SIZE]);
            Ok(Response::Profile(ProfileChunk {
                version,
                index: payload[4],
                profile_id: payload[5],
                flags: ProfileFlags::from_byte(payload[6]),
                chunk_len: payload[7],
                label_chunk,
            }))
        }
        other => Err(DecodeError::UnknownResponseType(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_commands_match_v4_spec() {
        let mut expected = [0u8; REPORT_SIZE];
        expected[0..4].copy_from_slice(&[0x43, 0x53, 0x04, 0x01]);
        assert_eq!(Command::Query.encode(), expected);

        expected[3..6].copy_from_slice(&[0x02, 0xFF, 0x01]);
        assert_eq!(
            Command::Source {
                source_id: SOURCE_ID_UNMAPPED,
                suppress_layer: true,
            }
            .encode(),
            expected
        );

        expected[3..6].copy_from_slice(&[0x03, 0x00, 0x00]);
        assert_eq!(Command::Bye.encode(), expected);

        expected[3..6].copy_from_slice(&[0x04, 0x02, 0x00]);
        assert_eq!(Command::SetProfile { profile_id: 2 }.encode(), expected);

        expected[3..6].copy_from_slice(&[0x05, 0x01, 0x01]);
        assert_eq!(Command::GetProfile { index: 1, chunk: 1 }.encode(), expected);
    }

    #[test]
    fn decode_ack_evt_and_profile_reports() {
        let mut raw = [0u8; REPORT_SIZE];
        raw[0..11].copy_from_slice(&[0x43, 0x53, 0x04, 0x01, 0x03, 0x1D, 0x12, 0x02, 0x04, 0x03, 0x02]);
        let rsp = decode_response(&raw).expect("valid ack");
        assert_eq!(
            rsp,
            Response::Ack(Ack {
                version: 4,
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
                profile_id: 4,
                profile_count: 3,
                flags2: AckFlags2 {
                    profile_changed: false,
                    profile_is_override: true,
                    raw: 0x02,
                },
            })
        );

        let mut evt_raw = [0u8; REPORT_SIZE];
        evt_raw[0..11].copy_from_slice(&[0x43, 0x53, 0x04, 0x02, 0x01, 0x51, 0x00, 0x02, 0x04, 0x03, 0x03]);
        let evt = decode_response(&evt_raw).expect("valid evt");
        match evt {
            Response::Evt(a) => {
                assert!(a.flags.sync_req);
                assert!(a.flags2.profile_changed);
                assert!(a.flags2.profile_is_override);
                assert_eq!(a.profile_id, 4);
                assert_eq!(a.profile_count, 3);
            }
            other => panic!("expected Evt, got {other:?}"),
        }

        let mut prof_raw = [0u8; REPORT_SIZE];
        prof_raw[0..8].copy_from_slice(&[0x43, 0x53, 0x04, 0x03, 0x00, 0x01, 0x1C, 0x0C]);
        prof_raw[8..20].copy_from_slice(b"Mac Naginata");
        let prof = decode_response(&prof_raw).expect("valid profile chunk");
        match prof {
            Response::Profile(p) => {
                assert_eq!(p.index, 0);
                assert_eq!(p.profile_id, 1);
                assert!(p.flags.has_any_layer);
                assert!(p.flags.is_endpoint_default);
                assert!(p.flags.is_active);
                assert!(!p.flags.has_more);
                assert_eq!(p.flags.chunk, 0);
                assert_eq!(p.chunk_bytes(), b"Mac Naginata");
            }
            other => panic!("expected Profile, got {other:?}"),
        }
    }

    #[test]
    fn decode_err_including_legacy_8_byte_v3_mismatch() {
        let legacy_v3_err = [0x43, 0x53, 0x03, 0xFF, 0x00, 0x01, 0x00, 0x00];
        let rsp = decode_response(&legacy_v3_err).expect("legacy 8B ERR decodes");
        assert_eq!(
            rsp,
            Response::Err(ErrResponse {
                version: 3,
                source_id: 0,
                code: ErrCode::BadHeaderOrVersion,
                sender: Sender::Usb,
            })
        );

        let mut bad_arg = [0u8; REPORT_SIZE];
        bad_arg[0..7].copy_from_slice(&[0x43, 0x53, 0x04, 0xFF, 0x01, 0x04, 0x00]);
        assert_eq!(
            decode_response(&bad_arg).expect("v4 ERR_BAD_ARG"),
            Response::Err(ErrResponse {
                version: 4,
                source_id: 1,
                code: ErrCode::BadArg,
                sender: Sender::Usb,
            })
        );
    }

    #[test]
    fn decode_rejects_malformed_and_old_version_acks() {
        assert_eq!(decode_response(&[0x43, 0x53, 0x04]), Err(DecodeError::InvalidLength(3)));
        let mut v3_ack = [0u8; REPORT_SIZE];
        v3_ack[0..4].copy_from_slice(&[0x43, 0x53, 0x03, 0x01]);
        assert_eq!(decode_response(&v3_ack), Err(DecodeError::UnsupportedVersion(3)));
    }
}

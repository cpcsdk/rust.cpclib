//! The frames between the PC and the card, over TCP (or the USB serial port).
//!
//! A frame is `"DC"`, a kind (1 byte), the payload's length (u32, little endian), the payload,
//! and the CRC-32 of the kind, the length and the payload (u32, little endian). The PC sends a
//! [`Request`], the card answers each with a [`Response`].

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::crc::crc32_update;

const MAGIC: &[u8; 2] = b"DC";
/// Magic, kind, length.
const HEAD: usize = 2 + 1 + 4;
const TAIL: usize = 4;
/// The largest payload accepted: a snapshot of a CPC with 4 MB of RAM, with room to spare.
pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;

/// The version of the protocol, sent in [`Response::Ok`] to [`Request::Hello`].
pub const PROTOCOL_VERSION: u8 = 2;

mod kind {
    pub const HELLO: u8 = 0x01;
    pub const PUT_SNA: u8 = 0x02;
    pub const RESET: u8 = 0x03;
    pub const ROM_LOAD: u8 = 0x04;
    pub const ROM_OFF: u8 = 0x05;
    pub const CONSOLE: u8 = 0x06;
    pub const DISC_INSERT: u8 = 0x07;
    pub const DISC_EJECT: u8 = 0x08;
    pub const OK: u8 = 0x80;
    pub const ERROR: u8 = 0x81;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Who are you: the card answers its description.
    Hello,
    /// Restore this snapshot (V1, V2 or V3) and run it.
    PutSna(Vec<u8>),
    /// Reset the CPC (the card's ROMs stay).
    Reset,
    /// Put a ROM (up to 16 KB) in an upper ROM slot (0-31).
    RomLoad { slot: u8, data: Vec<u8> },
    /// Empty an upper ROM slot.
    RomOff { slot: u8 },
    /// What the CPC wrote on the card's console port since the last call.
    Console,
    /// Put this disc image (DSK, extended DSK or HFE) in the drive the card emulates on the
    /// CPC's external drive port (drive B).
    DiscInsert(Vec<u8>),
    /// Take the disc out of that drive.
    DiscEject
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    Ok(Vec<u8>),
    Error(String)
}

impl Response {
    pub fn ok_text(text: impl ToString) -> Self {
        Response::Ok(text.to_string().into_bytes())
    }

    pub fn error(text: impl ToString) -> Self {
        Response::Error(text.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    BadMagic,
    BadCrc,
    TooLarge(usize),
    UnknownKind(u8),
    BadPayload(&'static str)
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtocolError::BadMagic => write!(f, "not a DevCart frame"),
            ProtocolError::BadCrc => write!(f, "corrupted frame (CRC)"),
            ProtocolError::TooLarge(size) => write!(f, "frame too large ({size} bytes)"),
            ProtocolError::UnknownKind(kind) => write!(f, "unknown frame kind {kind:#04x}"),
            ProtocolError::BadPayload(what) => write!(f, "malformed {what}")
        }
    }
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEAD + payload.len() + TAIL);
    bytes.extend_from_slice(MAGIC);
    bytes.push(kind);
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(payload);
    let crc = crc32_update(0xFFFF_FFFF, &bytes[2..]) ^ 0xFFFF_FFFF;
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

/// A frame's kind, its payload, and the bytes it took.
type Frame<'a> = (u8, &'a [u8], usize);

/// The first frame of `buffer`: its kind, its payload and the bytes it took; `None` while it is
/// incomplete.
fn unframe(buffer: &[u8]) -> Result<Option<Frame<'_>>, ProtocolError> {
    if buffer.len() < 2 {
        return Ok(None);
    }
    if &buffer[..2] != MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    if buffer.len() < HEAD {
        return Ok(None);
    }
    let length = u32::from_le_bytes([buffer[3], buffer[4], buffer[5], buffer[6]]) as usize;
    if length > MAX_PAYLOAD {
        return Err(ProtocolError::TooLarge(length));
    }
    let total = HEAD + length + TAIL;
    if buffer.len() < total {
        return Ok(None);
    }
    let crc = crc32_update(0xFFFF_FFFF, &buffer[2..HEAD + length]) ^ 0xFFFF_FFFF;
    let sent = u32::from_le_bytes([
        buffer[HEAD + length],
        buffer[HEAD + length + 1],
        buffer[HEAD + length + 2],
        buffer[HEAD + length + 3]
    ]);
    if crc != sent {
        return Err(ProtocolError::BadCrc);
    }
    Ok(Some((buffer[2], &buffer[HEAD..HEAD + length], total)))
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Request::Hello => frame(kind::HELLO, &[]),
            Request::PutSna(sna) => frame(kind::PUT_SNA, sna),
            Request::Reset => frame(kind::RESET, &[]),
            Request::RomLoad { slot, data } => {
                let mut payload = Vec::with_capacity(1 + data.len());
                payload.push(*slot);
                payload.extend_from_slice(data);
                frame(kind::ROM_LOAD, &payload)
            },
            Request::RomOff { slot } => frame(kind::ROM_OFF, &[*slot]),
            Request::Console => frame(kind::CONSOLE, &[]),
            Request::DiscInsert(image) => frame(kind::DISC_INSERT, image),
            Request::DiscEject => frame(kind::DISC_EJECT, &[])
        }
    }

    /// The first request of `buffer` and the bytes it took; `None` while it is incomplete.
    pub fn decode(buffer: &[u8]) -> Result<Option<(Self, usize)>, ProtocolError> {
        let Some((kind, payload, used)) = unframe(buffer)?
        else {
            return Ok(None);
        };
        let request = match kind {
            kind::HELLO => Request::Hello,
            kind::PUT_SNA => Request::PutSna(payload.to_vec()),
            kind::RESET => Request::Reset,
            kind::ROM_LOAD => {
                let (&slot, data) = payload
                    .split_first()
                    .ok_or(ProtocolError::BadPayload("ROM load"))?;
                Request::RomLoad {
                    slot,
                    data: data.to_vec()
                }
            },
            kind::ROM_OFF => {
                let &[slot] = payload
                else {
                    return Err(ProtocolError::BadPayload("ROM off"));
                };
                Request::RomOff { slot }
            },
            kind::CONSOLE => Request::Console,
            kind::DISC_INSERT => Request::DiscInsert(payload.to_vec()),
            kind::DISC_EJECT => Request::DiscEject,
            other => return Err(ProtocolError::UnknownKind(other))
        };
        Ok(Some((request, used)))
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Response::Ok(payload) => frame(kind::OK, payload),
            Response::Error(message) => frame(kind::ERROR, message.as_bytes())
        }
    }

    pub fn decode(buffer: &[u8]) -> Result<Option<(Self, usize)>, ProtocolError> {
        let Some((kind, payload, used)) = unframe(buffer)?
        else {
            return Ok(None);
        };
        let response = match kind {
            kind::OK => Response::Ok(payload.to_vec()),
            kind::ERROR => Response::Error(String::from_utf8_lossy(payload).into_owned()),
            other => return Err(ProtocolError::UnknownKind(other))
        };
        Ok(Some((response, used)))
    }
}

#[cfg(test)]
mod test {
    use alloc::vec;

    use super::*;

    #[test]
    fn requests_round_trip() {
        for request in [
            Request::Hello,
            Request::PutSna(vec![1, 2, 3]),
            Request::Reset,
            Request::RomLoad {
                slot: 7,
                data: vec![0xC9; 16]
            },
            Request::RomOff { slot: 31 },
            Request::Console,
            Request::DiscInsert(vec![0xE5; 32]),
            Request::DiscEject
        ] {
            let bytes = request.encode();
            assert_eq!(
                Request::decode(&bytes).unwrap(),
                Some((request.clone(), bytes.len()))
            );
            assert_eq!(Request::decode(&bytes[..bytes.len() - 1]).unwrap(), None);
        }
    }

    #[test]
    fn a_corrupted_frame_is_refused() {
        let mut bytes = Response::ok_text("hello").encode();
        bytes[8] ^= 1;
        assert_eq!(Response::decode(&bytes), Err(ProtocolError::BadCrc));
        assert_eq!(
            Response::decode(b"XX\x80\0\0\0\0"),
            Err(ProtocolError::BadMagic)
        );
    }
}

//! The snapshots the card restores: the 256-byte header, then the memory dump, then (V3) chunks.
//! A V3 snapshot may hold its memory in `MEM0`..`MEM8` chunks (64 KB each, RLE-compressed when
//! shorter than 64 KB) instead of the dump.

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

pub const HEADER_SIZE: usize = 0x100;
const MAGIC: &[u8; 8] = b"MV - SNA";
const BANK_SET: usize = 64 * 1024;

/// Offsets of the header's fields the card uses.
pub mod offset {
    pub const VERSION: usize = 0x10;
    pub const AF: usize = 0x11;
    pub const R: usize = 0x19;
    pub const I: usize = 0x1A;
    pub const IFF0: usize = 0x1B;
    pub const IFF1: usize = 0x1C;
    pub const SP: usize = 0x21;
    pub const PC: usize = 0x23;
    pub const IM: usize = 0x25;
    pub const GA_PEN: usize = 0x2E;
    pub const GA_PALETTE: usize = 0x2F;
    pub const GA_ROMCFG: usize = 0x40;
    pub const GA_RAMCFG: usize = 0x41;
    pub const CRTC_SEL: usize = 0x42;
    pub const CRTC_REGS: usize = 0x43;
    pub const ROM_UP: usize = 0x55;
    pub const PPI_A: usize = 0x56;
    pub const PPI_C: usize = 0x58;
    pub const PPI_CTL: usize = 0x59;
    pub const PSG_SEL: usize = 0x5A;
    pub const PSG_REGS: usize = 0x5B;
    pub const DUMP_SIZE: usize = 0x6B;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnaError {
    TooShort,
    NotASnapshot,
    /// The dump announced is longer than the file.
    TruncatedDump {
        announced_kb: u16
    },
    /// A chunk's length goes past the end of the file.
    TruncatedChunk,
    /// A `MEMx` chunk that does not decode to 64 KB.
    BadMemoryChunk {
        index: u8
    },
    /// No memory at all.
    NoMemory
}

impl fmt::Display for SnaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SnaError::TooShort => write!(f, "shorter than a snapshot's header"),
            SnaError::NotASnapshot => write!(f, "not a snapshot (no \"MV - SNA\")"),
            SnaError::TruncatedDump { announced_kb } => {
                write!(
                    f,
                    "the memory dump ({announced_kb} KB) goes past the end of the file"
                )
            },
            SnaError::TruncatedChunk => write!(f, "a chunk goes past the end of the file"),
            SnaError::BadMemoryChunk { index } => {
                write!(f, "chunk MEM{index} does not decode to 64 KB")
            },
            SnaError::NoMemory => write!(f, "the snapshot holds no memory")
        }
    }
}

/// A snapshot, its memory decompressed.
#[derive(Clone, Debug)]
pub struct Snapshot {
    header: [u8; HEADER_SIZE],
    /// The CPC's RAM: banks 0-3, then the extra banks (4-7 for a 6128...), a multiple of 16 KB.
    memory: Vec<u8>
}

impl Snapshot {
    pub fn parse(bytes: &[u8]) -> Result<Self, SnaError> {
        if bytes.len() < HEADER_SIZE {
            return Err(SnaError::TooShort);
        }
        if &bytes[..8] != MAGIC {
            return Err(SnaError::NotASnapshot);
        }
        let mut header = [0; HEADER_SIZE];
        header.copy_from_slice(&bytes[..HEADER_SIZE]);

        let announced_kb =
            u16::from_le_bytes([header[offset::DUMP_SIZE], header[offset::DUMP_SIZE + 1]]);
        let dump_end = HEADER_SIZE + usize::from(announced_kb) * 1024;
        if dump_end > bytes.len() {
            return Err(SnaError::TruncatedDump { announced_kb });
        }
        let mut memory = bytes[HEADER_SIZE..dump_end].to_vec();

        // the V3 chunks
        let mut rest = &bytes[dump_end..];
        while rest.len() >= 8 {
            let id = &rest[..4];
            let length = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            // checked: on the card's 32-bit microcontroller, a length near 4 GB would wrap
            let end = length.checked_add(8).ok_or(SnaError::TruncatedChunk)?;
            let data = rest.get(8..end).ok_or(SnaError::TruncatedChunk)?;
            if &id[..3] == b"MEM" && (b'0'..=b'8').contains(&id[3]) {
                let index = id[3] - b'0';
                let content = Self::memory_chunk(data).ok_or(SnaError::BadMemoryChunk { index })?;
                let start = usize::from(index) * BANK_SET;
                if memory.len() < start + BANK_SET {
                    memory.resize(start + BANK_SET, 0);
                }
                memory[start..start + BANK_SET].copy_from_slice(&content);
            }
            rest = &rest[end..];
        }

        if memory.is_empty() {
            return Err(SnaError::NoMemory);
        }
        let blocks = memory.len().div_ceil(0x4000);
        memory.resize(blocks * 0x4000, 0);
        Ok(Self { header, memory })
    }

    /// A `MEMx` chunk's 64 KB: raw, or RLE (`E5 n v`: `n` times `v`, `E5 00`: `E5`).
    fn memory_chunk(data: &[u8]) -> Option<Vec<u8>> {
        if data.len() == BANK_SET {
            return Some(data.to_vec());
        }
        let mut content = Vec::with_capacity(BANK_SET);
        let mut bytes = data.iter().copied();
        while let Some(byte) = bytes.next() {
            if byte == 0xE5 {
                let amount = bytes.next()?;
                if amount == 0 {
                    content.push(0xE5);
                }
                else {
                    let value = bytes.next()?;
                    content.extend(core::iter::repeat_n(value, usize::from(amount)));
                }
            }
            else {
                content.push(byte);
            }
            if content.len() > BANK_SET {
                return None;
            }
        }
        (content.len() == BANK_SET).then_some(content)
    }

    pub fn header(&self) -> &[u8; HEADER_SIZE] {
        &self.header
    }

    pub fn version(&self) -> u8 {
        self.header[offset::VERSION]
    }

    pub fn memory(&self) -> &[u8] {
        &self.memory
    }

    /// The 16 KB blocks of the RAM.
    pub fn block_count(&self) -> usize {
        self.memory.len() / 0x4000
    }

    pub fn word(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.header[at], self.header[at + 1]])
    }

    pub fn pc(&self) -> u16 {
        self.word(offset::PC)
    }

    pub fn sp(&self) -> u16 {
        self.word(offset::SP)
    }

    /// IFF1: the interrupts enabled.
    pub fn interrupts_enabled(&self) -> bool {
        self.header[offset::IFF0] & 1 != 0
    }

    /// A minimal V2 snapshot of `memory` (64 KB or 128 KB), for tests and tools.
    pub fn build_v2(header_fields: &[(usize, u8)], memory: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; HEADER_SIZE];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[offset::VERSION] = 2;
        for &(at, value) in header_fields {
            bytes[at] = value;
        }
        let kb = (memory.len() / 1024) as u16;
        bytes[offset::DUMP_SIZE..offset::DUMP_SIZE + 2].copy_from_slice(&kb.to_le_bytes());
        bytes.extend_from_slice(memory);
        bytes
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn a_v2_snapshot_is_read() {
        let memory: Vec<u8> = (0..0x10000).map(|i| (i % 251) as u8).collect();
        let bytes = Snapshot::build_v2(&[(offset::PC, 0x34), (offset::PC + 1, 0x12)], &memory);
        let sna = Snapshot::parse(&bytes).unwrap();
        assert_eq!(sna.pc(), 0x1234);
        assert_eq!(sna.memory(), &memory[..]);
        assert_eq!(sna.block_count(), 4);
    }

    #[test]
    fn rle_memory_chunks_are_decompressed() {
        let mut bytes = Snapshot::build_v2(&[(offset::VERSION, 3)], &[]);
        // MEM1: E5 itself, then 0xFFFF times 7
        let mut chunk = vec![0xE5, 0x00];
        let mut left = 0xFFFF;
        while left > 0 {
            let n = left.min(255);
            chunk.extend([0xE5, n as u8, 7]);
            left -= n;
        }
        bytes.extend(b"MEM1");
        bytes.extend((chunk.len() as u32).to_le_bytes());
        bytes.extend(&chunk);
        let sna = Snapshot::parse(&bytes).unwrap();
        assert_eq!(sna.memory().len(), 128 * 1024, "MEM0 absent: zeroes");
        assert_eq!(sna.memory()[0x10000], 0xE5);
        assert!(sna.memory()[0x10001..].iter().all(|&b| b == 7));
    }

    #[test]
    fn broken_snapshots_are_refused() {
        assert_eq!(Snapshot::parse(b"MV").unwrap_err(), SnaError::TooShort);
        let mut bytes = Snapshot::build_v2(&[], &[0; 0x4000]);
        bytes[offset::DUMP_SIZE] = 64;
        assert!(matches!(
            Snapshot::parse(&bytes),
            Err(SnaError::TruncatedDump { .. })
        ));
        let mut bytes = Snapshot::build_v2(&[], &[]);
        bytes.extend(b"MEM0");
        bytes.extend(3u32.to_le_bytes());
        bytes.extend([0xE5, 1, 2]);
        assert_eq!(
            Snapshot::parse(&bytes).unwrap_err(),
            SnaError::BadMemoryChunk { index: 0 }
        );
    }
}

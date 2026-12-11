//! The restore stub (`stub/restore.asm`, assembled by basm into `stub/restore.bin`) and the page
//! the card builds from it for a snapshot: the stub, its two tables and its patched exit.

use alloc::vec;
use alloc::vec::Vec;

use crate::sna::{HEADER_SIZE, Snapshot, offset};

pub const PAGE_SIZE: usize = 0x4000;

/// The stub as basm assembles it (it ends at the exit's last byte; the rest of the page is 0).
pub const ASSEMBLED: &[u8] = include_bytes!("../stub/restore.bin");

/// The card's port that selects the page of the data window.
pub const PORT_PAGE: u16 = 0xFBD0;
/// The card's control port: bit 0, the data window on.
pub const PORT_CTRL: u16 = 0xFBD1;
/// Reads 'D' when a DevCart is there.
pub const PORT_ID: u16 = 0xFBD2;
/// A byte written there goes to the PC's console.
pub const PORT_CONSOLE: u16 = 0xFBDF;

/// Where the stub expects its tables, and its exit (see `restore.asm`).
pub const PAGES: usize = 0x3000;
pub const HEADER: usize = 0x3100;
pub const EXIT_SP: usize = 0x3FEC;
pub const EXIT_EI: usize = 0x3FEF;
pub const EXIT_JP: u16 = 0x3FF0;

/// The opcode fetches between the stub's `LD R,A` and the snapshot's first instruction: the R
/// written is the snapshot's minus these, so R is the snapshot's when its program starts.
const FETCHES_AFTER_LD_R: u8 = 21;

const EI: u8 = 0xFB;
const NOP: u8 = 0x00;

/// What the card serves to restore a snapshot: the stub's page (over &0000-&3FFF) and the pages of
/// its data window (over &C000-&FFFF), one per 16 KB block of the snapshot's RAM.
pub struct Restore {
    pub stub: Vec<u8>,
    pub pages: Vec<Vec<u8>>
}

/// The RAM configuration (`&7Fxx` value) and the destination of block `block` of a snapshot's
/// RAM: blocks 0-3 are the base 64 KB in place, the next ones the extra banks, each mapped at
/// &4000 (configurations C4-C7, then the next 64 KB with bits 3-5).
fn block_target(block: usize) -> (u8, u8) {
    if block < 4 {
        (0xC0, (block as u8) * 0x40)
    }
    else {
        let extra = block - 4;
        let configuration = 0xC4 | (extra % 4) as u8 | (((extra / 4) as u8 & 7) << 3);
        (configuration, 0x40)
    }
}

/// The most blocks the card restores: the base 64 KB and 512 KB of extra banks (configurations
/// C4-C7 with bits 3-5, 8 sets of 4 banks). The stub's table would hold more.
pub const MAX_BLOCKS: usize = 4 + 8 * 4;
const _: () = assert!(
    PAGES + MAX_BLOCKS * 3 < HEADER,
    "the table runs into the header"
);

pub fn restore(sna: &Snapshot) -> Result<Restore, &'static str> {
    let blocks = sna.block_count();
    if blocks > MAX_BLOCKS {
        return Err("the snapshot has more RAM than the card can restore");
    }
    let mut stub = vec![0; PAGE_SIZE];
    stub[..ASSEMBLED.len()].copy_from_slice(ASSEMBLED);

    let pages = (0..blocks)
        .map(|block| sna.memory()[block * PAGE_SIZE..(block + 1) * PAGE_SIZE].to_vec())
        .collect();
    // the last block first: on a CPC with fewer banks than the snapshot (a 6128 without
    // expansion, a 576 KB snapshot), configurations CC-FF fall back on banks 4-7, and the blocks
    // restored last, the right ones, win
    for (entry, block) in (0..blocks).rev().enumerate() {
        let (configuration, destination) = block_target(block);
        let entry = PAGES + entry * 3;
        stub[entry] = configuration;
        stub[entry + 1] = destination;
        stub[entry + 2] = block as u8;
    }
    stub[PAGES + blocks * 3] = 0;

    let header = &mut stub[HEADER..HEADER + HEADER_SIZE];
    header.copy_from_slice(sna.header());
    let r = header[offset::R];
    header[offset::R] = (r & 0x80) | (r.wrapping_sub(FETCHES_AFTER_LD_R) & 0x7F);

    let [sp_low, sp_high] = sna.sp().to_le_bytes();
    let [pc_low, pc_high] = sna.pc().to_le_bytes();
    stub[EXIT_SP + 1] = sp_low;
    stub[EXIT_SP + 2] = sp_high;
    stub[EXIT_EI] = if sna.interrupts_enabled() { EI } else { NOP };
    let jp = usize::from(EXIT_JP);
    stub[jp + 1] = pc_low;
    stub[jp + 2] = pc_high;

    Ok(Restore { stub, pages })
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn the_extra_banks_are_mapped_at_4000() {
        assert_eq!(block_target(0), (0xC0, 0x00));
        assert_eq!(block_target(3), (0xC0, 0xC0));
        assert_eq!(block_target(4), (0xC4, 0x40));
        assert_eq!(block_target(7), (0xC7, 0x40));
        assert_eq!(block_target(8), (0xCC, 0x40), "the next 64 KB");
    }

    #[test]
    fn the_exit_is_patched() {
        let memory = vec![0; 0x20000];
        let bytes = Snapshot::build_v2(
            &[
                (offset::PC, 0x00),
                (offset::PC + 1, 0x40),
                (offset::SP, 0xF0),
                (offset::SP + 1, 0xBF),
                (offset::IFF0, 1),
                (offset::R, 0x85)
            ],
            &memory
        );
        let restore = restore(&Snapshot::parse(&bytes).unwrap()).unwrap();
        let stub = &restore.stub;
        assert_eq!(&stub[EXIT_SP..EXIT_SP + 3], &[0x31, 0xF0, 0xBF]);
        assert_eq!(stub[EXIT_EI], EI);
        assert_eq!(
            &stub[EXIT_JP as usize..EXIT_JP as usize + 3],
            &[0xC3, 0x00, 0x40]
        );
        assert_eq!(
            stub[HEADER + offset::R],
            0x80 | (0x05u8.wrapping_sub(21) & 0x7F)
        );
        assert_eq!(restore.pages.len(), 8);
        assert_eq!(
            &stub[PAGES..PAGES + 3],
            &[0xC7, 0x40, 7],
            "the last block first"
        );
        assert_eq!(&stub[PAGES + 7 * 3..PAGES + 8 * 3 + 1], &[0xC0, 0x00, 0, 0]);
    }

    #[test]
    fn more_than_576_kb_is_refused() {
        let ok = Snapshot::build_v2(&[], &vec![0; MAX_BLOCKS * PAGE_SIZE]);
        assert!(restore(&Snapshot::parse(&ok).unwrap()).is_ok());
        let too_much = Snapshot::build_v2(&[], &vec![0; (MAX_BLOCKS + 1) * PAGE_SIZE]);
        assert!(restore(&Snapshot::parse(&too_much).unwrap()).is_err());
    }
}

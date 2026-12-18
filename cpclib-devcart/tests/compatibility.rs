//! The card reads what cpclib writes, and its stub is what basm assembles.

use cpclib_devcart::sna::Snapshot;
use cpclib_devcart::stub::ASSEMBLED;
use cpclib_sna::{Snapshot as CpclibSnapshot, SnapshotFlag, SnapshotVersion};

#[test]
fn v2_and_compressed_v3_snapshots_of_cpclib_are_read() {
    let mut sna = CpclibSnapshot::new_6128().unwrap();
    // a pattern RLE compresses (runs) and one it does not
    for address in 0..0x20000u32 {
        let byte = if address < 0x8000 {
            0x42
        }
        else {
            (address % 253) as u8
        };
        sna.set_byte(address, byte);
    }
    sna.set_value(SnapshotFlag::Z80_PC, 0x8123).unwrap();
    sna.set_value(SnapshotFlag::Z80_SP, 0xBFF0).unwrap();

    for version in [SnapshotVersion::V2, SnapshotVersion::V3] {
        let mut bytes = Vec::new();
        sna.write_all(&mut bytes, version).unwrap();
        let read = Snapshot::parse(&bytes).unwrap_or_else(|e| panic!("{version:?}: {e}"));
        assert_eq!(read.pc(), 0x8123, "{version:?}");
        assert_eq!(read.sp(), 0xBFF0, "{version:?}");
        assert_eq!(read.memory().len(), 0x20000, "{version:?}");
        for address in 0..0x20000u32 {
            assert_eq!(
                read.memory()[address as usize],
                sna.get_byte(address),
                "{version:?} at {address:#x}"
            );
        }
    }
}

#[test]
fn the_stub_binary_is_the_assembled_source() {
    let source = include_str!("../stub/restore.asm");
    let bytes = cpclib_asm::assemble(source).unwrap();
    assert_eq!(
        bytes.len(),
        ASSEMBLED.len(),
        "stub/restore.bin is stale: run `basm restore.asm -o restore.bin` in stub/"
    );
    assert!(
        bytes == ASSEMBLED,
        "stub/restore.bin is stale: run `basm restore.asm -o restore.bin` in stub/"
    );
}

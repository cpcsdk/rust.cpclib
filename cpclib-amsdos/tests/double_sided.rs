//! Double sided discs: two AMSDOS sides, each with its own catalog.
//!
//! The tracks of the two sides alternate in a DSK (track 0 side 0, track 0
//! side 1, track 1 side 0...), and the sectors of the second side keep the
//! head number 0 in their ID, as on a disc that is turned over: such a disc
//! must be read back, side by side, once saved.

use camino_tempfile::tempdir;
use cpclib_amsdos::{AmsdosDisc, AmsdosAddBehavior, AmsdosFile, AmsdosFileName, AmsdosManagerNonMut};
use cpclib_disc::builder::double_head_data42_dsk;
use cpclib_disc::disc::Disc;
use cpclib_disc::edsk::Head;
use cpclib_disc::{open_disc, open_or_create_disc};

fn file(name: &str, content: &[u8]) -> AmsdosFile {
    let name = AmsdosFileName::try_from(name).unwrap();
    AmsdosFile::binary_file_from_buffer(&name, 0x4000, 0x4000, content).unwrap()
}

fn names<D: Disc>(disc: &D, head: Head) -> Vec<String> {
    AmsdosManagerNonMut::new_from_disc(disc, head)
        .catalog()
        .unwrap()
        .visible_entries()
        .map(|e| e.to_string())
        .collect()
}

fn content<D: Disc>(disc: &D, head: Head, name: &str) -> Option<Vec<u8>> {
    disc.get_amsdos_file(head, AmsdosFileName::try_from(name).unwrap())
        .unwrap()
        .map(|f| f.content().to_vec())
}

#[test]
fn the_tracks_of_the_two_sides_alternate_in_the_file() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ds.dsk");
    double_head_data42_dsk().save(&path).unwrap();

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes[0x30], 42, "tracks");
    assert_eq!(bytes[0x31], 2, "sides");
    assert_eq!(bytes.len(), 0x100 + 84 * (0x100 + 9 * 512));

    let mut offset = 0x100;
    for slot in 0..84usize {
        assert_eq!(&bytes[offset..offset + 10], b"Track-Info", "slot {slot}");
        assert_eq!(usize::from(bytes[offset + 0x10]), slot / 2, "track of the slot {slot}");
        assert_eq!(usize::from(bytes[offset + 0x11]), slot % 2, "side of the slot {slot}");
        // the ID of the first sector: its track, the head 0 on both sides
        assert_eq!(usize::from(bytes[offset + 0x18]), slot / 2);
        assert_eq!(bytes[offset + 0x19], 0);
        offset += usize::from(bytes[0x34 + slot]) * 256;
    }
    assert_eq!(offset, bytes.len());
}

#[test]
fn each_side_keeps_its_files_once_saved_and_opened_again() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ds.dsk");

    let mut disc = open_or_create_disc(&path, true).unwrap();
    assert_eq!(disc.nb_heads(), 2);
    disc.add_amsdos_file(&file("A.BIN", b"side zero"), Head::A, false, false, AmsdosAddBehavior::FailIfPresent)
        .unwrap();
    disc.save(&path).unwrap();

    // the second side is written in a disc read from its file, as several
    // tools do one after the other on the same disc
    let mut disc = open_disc(&path, true).unwrap();
    assert_eq!(disc.nb_heads(), 2);
    let head = disc.head_for_side(1).unwrap();
    disc.add_amsdos_file(&file("B.BIN", b"side one"), head, false, false, AmsdosAddBehavior::FailIfPresent)
        .unwrap();
    // the same name on the other side is another file
    disc.add_amsdos_file(&file("A.BIN", b"another"), head, false, false, AmsdosAddBehavior::FailIfPresent)
        .unwrap();
    disc.save(&path).unwrap();

    let disc = open_disc(&path, true).unwrap();
    assert_eq!(names(&disc, Head::A), ["0:A.BIN 1K"]);
    assert_eq!(names(&disc, Head::B), ["0:B.BIN 1K", "0:A.BIN 1K"]);
    assert_eq!(content(&disc, Head::A, "A.BIN").unwrap(), b"side zero");
    assert_eq!(content(&disc, Head::B, "A.BIN").unwrap(), b"another");
    assert_eq!(content(&disc, Head::B, "B.BIN").unwrap(), b"side one");
    assert!(content(&disc, Head::A, "B.BIN").is_none());
}

#[test]
fn a_side_is_as_large_as_a_single_sided_disc() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ds.dsk");
    let mut disc = open_or_create_disc(&path, true).unwrap();

    // 178K a side for AMSDOS: 10 files of 16K and their header, 17K each
    for head in [Head::A, Head::B] {
        for idx in 0..10 {
            let name = format!("F{idx}.BIN");
            disc.add_amsdos_file(&file(&name, &vec![idx; 16 * 1024]), head, false, false, AmsdosAddBehavior::FailIfPresent)
                .unwrap_or_else(|e| panic!("{name} on {head:?}: {e}"));
        }
    }
    disc.save(&path).unwrap();

    let disc = open_disc(&path, true).unwrap();
    for head in [Head::A, Head::B] {
        assert_eq!(content(&disc, head, "F0.BIN").unwrap(), vec![0; 16 * 1024]);
        assert_eq!(content(&disc, head, "F9.BIN").unwrap(), vec![9; 16 * 1024]);
    }
}

#[test]
fn a_single_sided_disc_has_no_side_1() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ss.dsk");
    let disc = open_or_create_disc(&path, false).unwrap();
    assert_eq!(disc.nb_heads(), 1);
    assert_eq!(disc.head_for_side(0), Ok(Head::A));
    assert!(disc.head_for_side(1).unwrap_err().contains("single sided"));
    disc.save(&path).unwrap();

    // an existing disc is given as it is, whatever is asked
    let disc = open_or_create_disc(&path, true).unwrap();
    assert_eq!(disc.nb_heads(), 1);
    assert!(disc.head_for_side(1).is_err());
}

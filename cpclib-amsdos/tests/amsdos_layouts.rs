//! The AMSDOS manager on the three formats of AMSDOS, and what an editor of discs needs of it:
//! the free space, the attributes, the header, the exact length of a file without one.

use cpclib_amsdos::{
    AmsdosAddBehavior, AmsdosFile, AmsdosFileName, AmsdosLayout, AmsdosManagerMut,
    AmsdosManagerNonMut
};
use cpclib_disc::cfg::DiscConfig;
use cpclib_disc::edsk::{ExtendedDsk, Head};

fn disc(first: u8, sectors: u8) -> ExtendedDsk {
    let ids: Vec<String> = (0..sectors).map(|i| format!("0x{:02x}", first + i)).collect();
    let heads = vec!["0"; usize::from(sectors)].join(",");
    let tracks: Vec<String> = (0..40).map(|t| t.to_string()).collect();
    let cfg = format!(
        "NbTrack = 40\nNbHead = 1\n\n[Track:{}]\nSectorSize = 512\nGap3 = 0x4e\nSectorID = {}\nsectorIDHead = {}\n",
        tracks.join(","),
        ids.join(","),
        heads
    );
    let cfg: DiscConfig = cfg.parse().unwrap();
    let mut dsk: ExtendedDsk = cfg.into();
    // a formatted disc is filled with &E5: an empty directory
    for track in 0..40 {
        for r in first..first + sectors {
            use cpclib_disc::disc::Disc;
            dsk.sector_write_bytes(Head::A, track, r, &[0xe5; 512]).unwrap();
        }
    }
    dsk
}

#[test]
fn the_three_formats_hold_files_where_amsdos_puts_them() {
    use cpclib_disc::disc::Disc;
    for (first, sectors, reserved, free) in
        [(0xc1, 9, 0, 178), (0x41, 9, 2, 169), (0x01, 8, 1, 154)]
    {
        let mut dsk = disc(first, sectors);
        let layout = AmsdosLayout::of(&dsk, Head::A).unwrap();
        assert_eq!(layout.reserved_tracks, reserved);
        assert_eq!(
            AmsdosManagerNonMut::new_from_disc(&dsk, Head::A)
                .free_space()
                .unwrap(),
            free,
            "format &{first:02X}"
        );

        // 20K and a bit: two entries, a bloc across two tracks
        let data: Vec<u8> = (0..20_500u32).map(|i| (i * 7) as u8).collect();
        let name = AmsdosFileName::new_correct_case(0, "BIG", "BIN").unwrap();
        let file = AmsdosFile::binary_file_from_buffer(&name, 0x4000, 0x4000, &data).unwrap();
        let mut manager = AmsdosManagerMut::new_from_disc(&mut dsk, Head::A);
        manager
            .add_file(&file, None, false, false, AmsdosAddBehavior::FailIfPresent)
            .unwrap();
        // a file without header: its length to the record
        let ascii = AmsdosFileName::new_correct_case(0, "TEXT", "TXT").unwrap();
        let text = AmsdosFile::ascii_file_from_buffer_with_name(&ascii, &[b'A'; 300]);
        manager
            .add_file(&text, Some(&ascii), false, false, AmsdosAddBehavior::FailIfPresent)
            .unwrap();

        // the directory is on the first track after the reserved ones
        let directory = dsk
            .sector_read_bytes(Head::A, reserved, first)
            .unwrap();
        assert_eq!(&directory[1..9], b"BIG     ");
        assert_eq!(&directory[33..41], b"BIG     ");
        assert_eq!(directory[32 + 12], 1, "the second extent");

        let manager = AmsdosManagerNonMut::new_from_disc(&dsk, Head::A);
        let read = manager.get_file(name).unwrap().unwrap();
        assert_eq!(read.content(), &data[..]);
        let read = manager.get_file(ascii).unwrap().unwrap();
        assert_eq!(read.content().len(), 384, "3 records");
        assert_eq!(manager.free_space().unwrap(), free - 21 - 1);
        let catalog = manager.catalog().unwrap().to_amsdos_catalog();
        assert_eq!(catalog.iter().count(), 2);
        assert_eq!(catalog[0].entries_idx(), &[0, 1]);
    }
}

#[test]
fn attributes_and_header_change() {
    let mut dsk = disc(0xc1, 9);
    let name = AmsdosFileName::new_correct_case(0, "PROG", "BIN").unwrap();
    let file = AmsdosFile::binary_file_from_buffer(&name, 0x4000, 0x4000, &[1, 2, 3]).unwrap();
    let mut manager = AmsdosManagerMut::new_from_disc(&mut dsk, Head::A);
    manager
        .add_file(&file, None, false, false, AmsdosAddBehavior::FailIfPresent)
        .unwrap();
    manager.set_attributes(name, true, true).unwrap();
    let mut header = file.header().unwrap();
    header
        .set_file_type_value(5)
        .set_loading_address(0xc000)
        .set_execution_address(0xc010);
    manager.update_header(name, &header).unwrap();

    let manager = AmsdosManagerNonMut::new_from_disc(&dsk, Head::A);
    let catalog = manager.catalog().unwrap().to_amsdos_catalog();
    assert!(catalog[0].read_only() && catalog[0].system());
    let read = manager.get_file(name).unwrap().unwrap();
    let header = read.header().unwrap();
    assert!(header.is_checksum_valid());
    assert_eq!(header.file_type_name(), "Protected Screen image");
    assert_eq!(header.loading_address(), 0xc000);
    assert_eq!(header.execution_address(), 0xc010);
    assert_eq!(read.content(), &[1, 2, 3]);
}

#[test]
fn a_full_disc_says_so() {
    let mut dsk = disc(0xc1, 9);
    let name = AmsdosFileName::new_correct_case(0, "HUGE", "").unwrap();
    let file = AmsdosFile::ascii_file_from_buffer_with_name(&name, &vec![0; 179 * 1024]);
    let error = AmsdosManagerMut::new_from_disc(&mut dsk, Head::A)
        .add_file(&file, Some(&name), false, false, AmsdosAddBehavior::FailIfPresent)
        .unwrap_err();
    assert!(format!("{error:?}").contains("NoBlocAvailable"), "{error:?}");
}

#[test]
fn a_file_of_two_entries_keeps_its_header() {
    let mut dsk = disc(0xc1, 9);
    let name = AmsdosFileName::new_correct_case(0, "SCREEN", "SCR").unwrap();
    let file = AmsdosFile::binary_file_from_buffer(&name, 0xc000, 0, &[0; 16384]).unwrap();
    AmsdosManagerMut::new_from_disc(&mut dsk, Head::A)
        .add_file(&file, None, false, false, AmsdosAddBehavior::FailIfPresent)
        .unwrap();
    let manager = AmsdosManagerNonMut::new_from_disc(&dsk, Head::A);
    let read = manager.get_file(name).unwrap().unwrap();
    assert!(read.header().is_some());
    assert_eq!(read.content().len(), 16384);
}

#[test]
fn more_than_eight_entries_keep_the_first_ones() {
    // five files of two entries each: the ninth entry must not land on the first one
    let mut dsk = disc(0xc1, 9);
    let files: Vec<(AmsdosFileName, Vec<u8>)> = (0..5u32)
        .map(|n| {
            let name = AmsdosFileName::new_correct_case(0, format!("FILE{n}"), "BIN").unwrap();
            let data: Vec<u8> = (0..22_200u32).map(|i| (i * 3 + n) as u8).collect();
            (name, data)
        })
        .collect();
    for (name, data) in &files {
        let file = AmsdosFile::binary_file_from_buffer(name, 0x1500, 0x1500, data).unwrap();
        AmsdosManagerMut::new_from_disc(&mut dsk, Head::A)
            .add_file(&file, None, false, false, AmsdosAddBehavior::FailIfPresent)
            .unwrap();
    }
    let manager = AmsdosManagerNonMut::new_from_disc(&dsk, Head::A);
    assert_eq!(manager.catalog().unwrap().used_entries().count(), 10);
    for (name, data) in &files {
        let read = manager.get_file(*name).unwrap().unwrap();
        assert_eq!(read.content(), &data[..], "{name:?}");
    }
}

#[test]
fn an_entry_short_of_blocs_is_an_error() {
    use cpclib_disc::disc::Disc;
    let mut dsk = disc(0xc1, 9);
    let name = AmsdosFileName::new_correct_case(0, "PROG", "BIN").unwrap();
    let file = AmsdosFile::binary_file_from_buffer(&name, 0x4000, 0x4000, &[1; 3000]).unwrap();
    AmsdosManagerMut::new_from_disc(&mut dsk, Head::A)
        .add_file(&file, None, false, false, AmsdosAddBehavior::FailIfPresent)
        .unwrap();
    let mut sector = dsk.sector_read_bytes(Head::A, 0, 0xc1).unwrap();
    sector[16..32].fill(0);
    dsk.sector_write_bytes(Head::A, 0, 0xc1, &sector).unwrap();
    let manager = AmsdosManagerNonMut::new_from_disc(&dsk, Head::A);
    assert!(manager.get_file(name).is_err());
}

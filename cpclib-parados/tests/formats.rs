//! ParaDOS's formats: where the directory and the blocs go.

use cpclib_amsdos::{AmsdosAddBehavior, AmsdosFile, AmsdosFileName};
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
fn files_are_written_and_read_as_parados_lays_them_out() {
    use cpclib_disc::disc::Disc;
    // first sector, extents per entry, free kilobytes, sectors of a bloc
    for (first, extents, free, per_bloc) in
        [(0x91, 2, 396, 4), (0x81, 1, 198, 2)]
    {
        // 40 tracks: the blocs stop at the end of the disc
        let mut dsk = disc(first, 10);
        let layout = cpclib_parados::layout(&dsk, Head::A).unwrap();
        assert_eq!(layout.block_sectors, per_bloc);
        // the directory is two blocs
        let free = free.min(40 * 10 / 2 - usize::from(per_bloc));
        assert_eq!(
            cpclib_parados::manager(&dsk, Head::A).unwrap().free_space().unwrap(),
            free,
            "format &{first:02X}"
        );

        // 60K: several entries whatever their size
        let data: Vec<u8> = (0..60_000u32).map(|i| (i * 7 + i / 512) as u8).collect();
        let name = AmsdosFileName::new_correct_case(0, "BIG", "BIN").unwrap();
        let file = AmsdosFile::binary_file_from_buffer(&name, 0x40, 0x40, &data).unwrap();
        let records = (data.len() + 128usize).div_ceil(128);
        let mut manager = cpclib_parados::manager_mut(&mut dsk, Head::A).unwrap();
        manager
            .add_file(&file, None, false, false, AmsdosAddBehavior::FailIfPresent)
            .unwrap();

        // the first entry: its last extent, the records of that one, the blocs after the
        // directory's two
        let directory = dsk.sector_read_bytes(Head::A, 0, first).unwrap();
        assert_eq!(&directory[1..9], b"BIG     ");
        assert_eq!((directory[12], directory[15]), (extents - 1, 128));
        assert_eq!(&directory[16..18], &[2, 3]);
        // the last one holds what remains
        let per_entry = 128 * usize::from(extents);
        let entries = records.div_ceil(per_entry);
        let left = records - (entries - 1) * per_entry;
        let last = &directory[(entries - 1) * 32..entries * 32];
        let extent = (entries - 1) * usize::from(extents) + (left - 1) / 128;
        assert_eq!(usize::from(last[12]), extent, "&{first:02X}");
        assert_eq!(usize::from(last[15]), left - (left - 1) / 128 * 128);

        let manager = cpclib_parados::manager(&dsk, Head::A).unwrap();
        let read = manager.get_file(name).unwrap().unwrap();
        assert_eq!(read.content(), &data[..]);
        let catalog = manager.catalog().unwrap().to_amsdos_catalog();
        let block_size = layout.block_size();
        let used = (records * 128).div_ceil(block_size) * block_size / 1024;
        assert_eq!(catalog[0].size(), used);
        assert_eq!(manager.free_space().unwrap(), free - used);

        cpclib_parados::manager_mut(&mut dsk, Head::A).unwrap()
            .erase_file(name, true)
            .unwrap();
        let manager = cpclib_parados::manager(&dsk, Head::A).unwrap();
        assert_eq!(manager.free_space().unwrap(), free);
    }
}

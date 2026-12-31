//! The rules of the format (its conformance checklist), on files made here.

use cpclib_cpr::{CartridgeBank, Cpr};
use cpclib_cro::{Cro, Group, Layout, Machines, NO_MASK, PAGE, Rom, RomKind, Status};

fn chunk(code: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = code.to_vec();
    v.extend((data.len() as u32).to_le_bytes());
    v.extend(data);
    if data.len() % 2 == 1 {
        v.push(0);
    }
    v
}

fn file(body: &[&[u8]]) -> Vec<u8> {
    let mut content = b"CRO ".to_vec();
    content.extend(body.concat());
    chunk(b"RIFF", &content)
}

fn page(fill: u8) -> Vec<u8> {
    vec![fill; PAGE]
}

fn bank(physical: u32, fill: u8) -> Rom {
    Rom::new(RomKind::Bankable, 1, physical, "", page(fill))
}

/// The example of the guide: holes, and a mask on the last group.
fn three_groups() -> Cro {
    let mut groups = vec![
        Group::new(0, "first"),
        Group::new(1, "second"),
        Group::new(5, "third"),
    ];
    for (group, pages) in groups
        .iter_mut()
        .zip([&[0, 1, 4, 6][..], &[0, 2, 4], &[0, 1]])
    {
        group.mask = 0x7FFFF;
        for physical in pages {
            group
                .roms
                .push(bank(*physical, (group.number * 16 + physical + 1) as u8));
        }
    }
    groups[2].mask = 0x7FFF;
    groups.into()
}

#[test]
fn what_is_written_is_read_again() {
    let mut cro = three_groups();
    cro.groups[0].machines = "6128+, gx4000".parse().unwrap();
    // an odd label, an odd ROM: padded
    cro.groups[1].label = "odd".to_owned();
    cro.groups[1].roms[0].data.pop();
    cro.groups[1].roms[1].kind = None;
    cro.groups[1].roms[1].logical = None;
    let bytes = cro.to_bytes();
    assert_eq!(
        bytes.len() - 8,
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize
    );
    assert_eq!(Cro::from_buffer(&bytes).unwrap(), cro);
}

#[test]
fn what_is_no_cro_is_refused() {
    for (data, what) in [
        (vec![], "nothing"),
        (b"RIFF".to_vec(), "a header cut short"),
        (
            Cpr::empty()
                .banks()
                .iter()
                .flat_map(|b| b.data().to_vec())
                .collect(),
            "no cartridge"
        ),
        (chunk(b"RIFF", b"AMS!"), "a CPR"),
        (file(&[]), "no group"),
        (file(&[&chunk(b"JUNK", b"abc")]), "no group either")
    ] {
        assert!(Cro::from_buffer(&data).is_err(), "{what}");
    }
    let whole = three_groups().to_bytes();
    for cut in [13, 21, 100, PAGE, whole.len() - 1] {
        assert!(Cro::from_buffer(&whole[..cut]).is_err(), "cut at {cut}");
    }
}

#[test]
fn only_the_data_are_needed() {
    let rom = |fill| chunk(b"ROM ", &chunk(b"RDT ", &page(fill)));
    let cro = Cro::from_buffer(&file(&[
        &chunk(b"GRRO", &[rom(1), rom(2)].concat()),
        &chunk(b"GRRO", &rom(3))
    ]))
    .unwrap();
    let [first, second] = &cro.groups[..]
    else {
        panic!("two groups")
    };
    assert_eq!((first.number, second.number), (0, 1), "their rank");
    assert_eq!(first.mask, NO_MASK);
    assert!(first.is_cartridge());
    assert_eq!(
        first.placed().map(|(page, _)| page).collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(cro.problems().is_empty());
}

#[test]
fn unknown_chunks_any_order_and_wrong_sizes_are_read_over() {
    let rom = [
        chunk(b"XTRA", b"odd"),
        chunk(b"RDT ", &page(7)),
        chunk(b"RLOG", &[1, 0]),
        chunk(b"RPHY", &3u32.to_le_bytes())
    ]
    .concat();
    let group = [
        chunk(b"NEWS", b"12345"),
        chunk(b"GMSK", &[0xFF; 3]),
        chunk(b"ROM ", &rom),
        chunk(b"GNUM", &4u32.to_le_bytes())
    ]
    .concat();
    let data = file(&[&chunk(b"JUNK", b"x"), &chunk(b"GRRO", &group)]);
    let cro = Cro::from_buffer(&data).unwrap();
    let group = &cro.groups[0];
    assert_eq!((group.number, group.mask), (4, NO_MASK));
    assert_eq!(
        (group.roms[0].physical, group.roms[0].logical),
        (Some(3), None)
    );
    assert_eq!(group.roms[0].data, page(7));
    // kept when the file is written again
    assert_eq!(Cro::from_buffer(&cro.to_bytes()).unwrap(), cro);
    assert_eq!(
        (
            cro.extra.len(),
            group.extra.len(),
            group.roms[0].extra.len()
        ),
        (1, 1, 1)
    );
}

#[test]
fn a_window_shows_a_group_at_a_time() {
    let cro = three_groups();
    let layout = Layout::new(&cro, 512 << 10).unwrap();
    assert_eq!(
        layout.groups.iter().map(|g| g.base).collect::<Vec<_>>(),
        [0, 0x1C000, 0x30000]
    );
    let mut window = layout.window();
    assert_eq!(window.read(&layout, 0x4000), 2, "page 1 of group 0");
    assert_eq!(window.read(&layout, 0x8000), 0, "a hole");
    window.select(&layout, 1);
    assert_eq!(window.read(&layout, 0x8000), 16 + 3, "page 2 of group 1");
    window.select(&layout, 5);
    assert_eq!(
        window.read(&layout, 0x8000),
        5 * 16 + 1,
        "the mask: page 0 again"
    );
    window.select(&layout, 9);
    assert_eq!(
        (window.group.number, window.status),
        (5, Status::UnknownGroup)
    );
    window.select(&layout, 0);
    assert_eq!(window.status, Status::Ok);

    assert!(
        Layout::new(&cro, 128 << 10).is_err(),
        "nothing is lost silently"
    );
}

#[test]
fn a_set_of_roms_says_what_each_is() {
    let mut set = Group::new(3, "6128");
    set.roms = vec![
        Rom::new(RomKind::Low, 0, 0, "OS", page(1)),
        Rom::new(RomKind::High, 0, 1, "BASIC", page(2)),
        Rom::new(RomKind::High, 7, 2, "AMSDOS", page(3)),
        Rom::new(RomKind::Multiface2, 0, 3, "MF2", vec![4; 0x2000]),
    ];
    assert!(!set.is_cartridge());
    assert_eq!(set.lower_rom().unwrap().name, "OS");
    assert_eq!(set.upper_rom(7).unwrap().name, "AMSDOS");
    assert_eq!(set.multiface_rom().unwrap().name, "MF2");
    assert!(set.problems().is_empty());
    set.roms
        .push(Rom::new(RomKind::High, 7, 2, "ParaDOS", page(5)));
    assert_eq!(
        set.problems().len(),
        1,
        "its number, not its page: {:?}",
        set.problems()
    );
}

#[test]
fn a_cartridge_goes_both_ways() {
    let mut cpr = Cpr::empty();
    for number in [0, 1, 3] {
        cpr.add_bank(CartridgeBank::new(number));
    }
    let group = Group::from_cpr(0, "game", &cpr);
    assert!(group.is_cartridge());
    assert_eq!(group.roms[2].logical, Some(7));
    assert_eq!(group.to_cpr().unwrap(), cpr);

    let mut big = Group::new(0, "");
    big.roms.push(bank(32, 1));
    assert!(big.to_cpr().is_err());
    assert!(big.problems().is_empty());
    big.roms.push(bank(32, 2));
    assert_eq!(big.problems().len(), 1, "two ROMs in a page");
}

#[test]
fn machines_have_a_preferred_one() {
    let machines = Machines::from(0x70);
    assert_eq!(machines.preferred(), Some(Machines::CPC6128_PLUS));
    assert_eq!(machines.to_string(), "6128+, 464+, GX4000");
    assert!(!machines.has(Machines::CPC464));
    assert!(Machines::from(0x80).is_empty(), "a bit of the future");
    assert!("CPC 5512".parse::<Machines>().is_err());
}

#[test]
fn a_list_of_cartridges_and_their_labels() {
    let cartridge = |page| {
        let mut cpr = Cpr::empty();
        cpr.add_bank(CartridgeBank::new(page));
        cpr
    };
    let cprs = [("Menu", cartridge(0)), ("Game", cartridge(3))];
    let mut cro = Cro::from_cprs(cprs.iter().map(|(label, cpr)| (*label, cpr)));
    assert_eq!(cro.add_cpr("More", &cprs[0].1), 2);
    let cro = Cro::from_buffer(&cro.to_bytes()).unwrap();
    let labels = cro.groups.iter().map(|g| (g.number, g.label.as_str()));
    assert_eq!(
        labels.collect::<Vec<_>>(),
        [(0, "Menu"), (1, "Game"), (2, "More")]
    );
    assert_eq!(cro.groups[1].to_cpr().unwrap(), cprs[1].1);
}

//! Every command, on files made here.

use camino_tempfile::tempdir;
use clap::Parser;
use cpclib_cpr::{CartridgeBank, Cpr};
use cpclib_cro::{Cro, Machines, RomKind};
use cpclib_crocli::CroCliArgs;

fn crocli(args: &str) -> Result<(), String> {
    let args = ["crocli"].into_iter().chain(args.split_whitespace());
    let args = CroCliArgs::try_parse_from(args).map_err(|e| e.to_string())?;
    cpclib_crocli::run(&args, &())
}

#[test]
fn a_set_of_roms_is_made_changed_and_taken_apart() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    for (name, fill, size) in [
        ("os", 1, 0x4000),
        ("basic", 2, 0x4000),
        ("big", 3, 0x8000),
        ("dos", 4, 0x4000)
    ] {
        fs_err::write(d.join(format!("{name}.rom")), vec![fill; size]).unwrap();
    }
    let load = || Cro::load(d.join("set.cro")).unwrap();

    crocli(&format!(
        "add {d}/set.cro {d}/os.rom --kind low --label Mine --machines 6128,664"
    ))
    .unwrap();
    crocli(&format!(
        "add {d}/set.cro {d}/basic.rom {d}/big.rom --kind high --logical 0"
    ))
    .unwrap();
    crocli(&format!(
        "add {d}/set.cro {d}/dos.rom --kind high --logical 7 --name AMSDOS"
    ))
    .unwrap();
    let cro = load();
    let group = &cro.groups[0];
    assert_eq!(cro.groups.len(), 1);
    assert_eq!(
        (group.label.as_str(), group.machines),
        ("Mine", Machines::CPC6128 | Machines::CPC664)
    );
    assert_eq!(
        group
            .upper_roms()
            .map(|(number, _)| number)
            .collect::<Vec<_>>(),
        [0, 1, 2, 7]
    );
    assert_eq!(
        group.placed().map(|(page, _)| page).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4]
    );
    assert!(cro.problems().is_empty());
    crocli(&format!("info {d}/set.cro")).unwrap();

    crocli(&format!("extract {d}/set.cro {d}/out")).unwrap();
    assert_eq!(
        fs_err::read(d.join("out/G00P04_AMSDOS.rom")).unwrap(),
        vec![4; 0x4000]
    );

    crocli(&format!("remove {d}/set.cro --group 0 --page 2,3")).unwrap();
    crocli(&format!(
        "set {d}/set.cro --group 0 --number 0x10 --mask &7FFF"
    ))
    .unwrap();
    let cro = load();
    assert_eq!((cro.groups[0].number, cro.groups[0].mask), (16, 0x7FFF));
    assert_eq!(cro.groups[0].roms.len(), 3);
    assert!(
        crocli(&format!("remove {d}/set.cro --group 16")).is_err(),
        "its only group"
    );
    assert!(
        crocli(&format!("remove {d}/set.cro --group 3")).is_err(),
        "no such group"
    );
}

#[test]
fn cartridges_become_groups_and_groups_cartridges() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut cpr = Cpr::empty();
    cpr.add_bank(CartridgeBank::new(0));
    cpr.add_bank(CartridgeBank::new(3));
    cpr.save(d.join("a.cpr")).unwrap();
    cpr.add_bank(CartridgeBank::new(31));
    cpr.save(d.join("b.cpr")).unwrap();

    crocli(&format!("add {d}/all.cro {d}/a.cpr {d}/b.cpr")).unwrap();
    crocli(&format!("add {d}/all.cro {d}/all.cro")).unwrap();
    let cro = Cro::load(d.join("all.cro")).unwrap();
    assert_eq!(
        cro.groups.iter().map(|g| g.number).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(
        (cro.groups[1].label.as_str(), cro.groups[1].roms[2].kind),
        ("b", Some(RomKind::Bankable))
    );

    assert!(
        crocli(&format!("extract {d}/all.cro {d}/again.cpr")).is_err(),
        "which one?"
    );
    crocli(&format!("extract {d}/all.cro {d}/again.cpr --group 1")).unwrap();
    assert_eq!(Cpr::load(d.join("again.cpr")).unwrap(), cpr);
    crocli(&format!("extract {d}/all.cro {d}/one.cro --group 1")).unwrap();
    assert_eq!(
        Cro::load(d.join("one.cro")).unwrap().groups,
        cro.groups[1..2]
    );
}

#[test]
fn each_cartridge_has_its_label() {
    let dir = tempdir().unwrap();
    let d = dir.path();
    let mut cpr = Cpr::empty();
    cpr.add_bank(CartridgeBank::new(0));
    for name in ["a", "b"] {
        cpr.save(d.join(format!("{name}.cpr"))).unwrap();
    }
    let labels = |cro: &str| {
        let cro = Cro::load(d.join(cro)).unwrap();
        cro.groups
            .into_iter()
            .map(|group| group.label)
            .collect::<Vec<_>>()
    };
    crocli(&format!(
        "add {d}/each.cro {d}/a.cpr {d}/b.cpr --label One --label Two"
    ))
    .unwrap();
    assert_eq!(labels("each.cro"), ["One", "Two"]);
    crocli(&format!("add {d}/all.cro {d}/a.cpr {d}/b.cpr --label Same")).unwrap();
    assert_eq!(labels("all.cro"), ["Same", "Same"]);
    crocli(&format!("add {d}/no.cro {d}/a.cpr --label One --label Two")).unwrap_err();
}

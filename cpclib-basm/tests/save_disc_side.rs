//! `SAVE "file", start, size, DSK, "disc.dsk", SIDE` on double sided discs
//! (two AMSDOS sides, each with its own catalog), and `--double-sided-disc`.

use std::sync::Arc;

use camino_tempfile::tempdir;
use cpclib_basm::*;
use cpclib_common::clap::Parser;
use cpclib_amsdos::{AmsdosFileName, AmsdosManagerNonMut};
use cpclib_disc::disc::Disc;
use cpclib_amsdos::AmsdosDisc as _;
use cpclib_disc::edsk::Head;
use cpclib_disc::open_disc;

/// Assemble `code`, where `{DSK}` stands for the disc `dsk`
fn basm(dir: &cpclib_common::camino::Utf8Path, name: &str, code: &str, options: &[&str]) -> Result<(), String> {
    let dsk = dir.join("out.dsk");
    let src = dir.join(name);
    // the separators of Windows would be escape sequences in the source's string
    let dsk = dsk.as_str().replace('\\', "/");
    std::fs::write(&src, code.replace("{DSK}", &dsk)).unwrap();

    let mut args = vec!["basm", src.as_str()];
    args.extend_from_slice(options);
    let args = BasmArgs::parse_from(args);
    process(&args, Arc::new(())).map(|_| ()).map_err(|e| format!("{e}"))
}

fn names(dir: &cpclib_common::camino::Utf8Path, head: Head) -> Vec<String> {
    let disc = open_disc(dir.join("out.dsk"), true).unwrap();
    AmsdosManagerNonMut::new_from_disc(&disc, head)
        .catalog()
        .unwrap()
        .visible_entries()
        .map(|e| e.to_string())
        .collect()
}

fn content(dir: &cpclib_common::camino::Utf8Path, head: Head, name: &str) -> Vec<u8> {
    let disc = open_disc(dir.join("out.dsk"), true).unwrap();
    disc.get_amsdos_file(head, AmsdosFileName::try_from(name).unwrap())
        .unwrap()
        .unwrap_or_else(|| panic!("{name} is missing"))
        .content()
        .to_vec()
}

const TWO_SIDES: &str = "
    org 0x4000
    db \"side zero\"
    org 0x5000
    db \"side one\"
    save \"A.BIN\", 0x4000, 9, DSK, \"{DSK}\"
    save \"B.BIN\", 0x5000, 8, DSK, \"{DSK}\", 1
    save \"C.BIN\", 0x4000, 4, DSK, \"{DSK}\", 0
";

#[test]
fn the_option_builds_a_double_sided_disc_and_save_selects_the_side() {
    let dir = tempdir().unwrap();
    basm(dir.path(), "a.asm", TWO_SIDES, &["--double-sided-disc"]).unwrap();

    assert_eq!(open_disc(dir.path().join("out.dsk"), true).unwrap().nb_heads(), 2);
    assert_eq!(names(dir.path(), Head::A), ["0:A.BIN 1K", "0:C.BIN 1K"]);
    assert_eq!(names(dir.path(), Head::B), ["0:B.BIN 1K"]);
    assert_eq!(content(dir.path(), Head::A, "A.BIN"), b"side zero");
    assert_eq!(content(dir.path(), Head::B, "B.BIN"), b"side one");
    assert_eq!(content(dir.path(), Head::A, "C.BIN"), b"side");
}

#[test]
fn a_later_assembling_adds_to_the_second_side() {
    let dir = tempdir().unwrap();
    basm(dir.path(), "a.asm", TWO_SIDES, &["--double-sided-disc"]).unwrap();
    // no option needed: the disc exists
    basm(
        dir.path(),
        "b.asm",
        " org 0x4000\n db \"more\"\n save \"D.BIN\", 0x4000, 4, DSK, \"{DSK}\", 1\n",
        &[]
    )
    .unwrap();

    assert_eq!(names(dir.path(), Head::A), ["0:A.BIN 1K", "0:C.BIN 1K"]);
    assert_eq!(names(dir.path(), Head::B), ["0:B.BIN 1K", "0:D.BIN 1K"]);
    assert_eq!(content(dir.path(), Head::B, "D.BIN"), b"more");
}

#[test]
fn a_first_save_on_the_side_1_builds_a_double_sided_disc() {
    let dir = tempdir().unwrap();
    basm(
        dir.path(),
        "a.asm",
        " org 0x4000\n db \"x\"\n save \"B.BIN\", 0x4000, 1, DSK, \"{DSK}\", 1\n save \"A.BIN\", 0x4000, 1, DSK, \"{DSK}\"\n",
        &[]
    )
    .unwrap();
    assert_eq!(names(dir.path(), Head::A), ["0:A.BIN 1K"]);
    assert_eq!(names(dir.path(), Head::B), ["0:B.BIN 1K"]);
}

#[test]
fn without_the_option_the_disc_is_single_sided_and_has_no_side_1() {
    let dir = tempdir().unwrap();
    let err = basm(dir.path(), "a.asm", TWO_SIDES, &[]).unwrap_err();
    assert!(err.contains("single sided"), "{err}");
    assert_eq!(open_disc(dir.path().join("out.dsk"), true).unwrap().nb_heads(), 1);
}

#[test]
fn a_side_is_0_or_1() {
    let dir = tempdir().unwrap();
    let err = basm(
        dir.path(),
        "a.asm",
        " org 0x4000\n db \"x\"\n save \"A.BIN\", 0x4000, 1, DSK, \"{DSK}\", 2\n",
        &["--double-sided-disc"]
    )
    .unwrap_err();
    assert!(err.contains("0 or 1 expected"), "{err}");
}

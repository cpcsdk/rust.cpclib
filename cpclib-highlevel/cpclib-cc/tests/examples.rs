//! The examples, and the headers that come with the compiler

mod common;
use camino::Utf8Path;
use camino_tempfile::tempdir;
use common::with_stack;
use cpclib_cc::{HEADERS, Options, build};

fn mixed() -> Options {
    Options {
        inputs: vec![Utf8Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/mixed/main.c")],
        ..Default::default()
    }
}

#[test]
fn the_firmware_header_agrees_with_basm() {
    let header = HEADERS
        .iter()
        .find(|(name, _)| *name == "cpc/firmware.h")
        .unwrap()
        .1;
    let directory = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../cpclib-asm/assets/firmware"
    );
    let mut equs = String::new();
    for file in fs_err::read_dir(directory).unwrap() {
        equs.push_str(&fs_err::read_to_string(file.unwrap().path()).unwrap());
    }
    let mut checked = 0;
    for line in header.lines().filter(|l| l.contains("__at(")) {
        let name = line
            .split('(')
            .next()
            .unwrap()
            .split_whitespace()
            .last()
            .unwrap();
        let address = line
            .split("__at(0x")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap();
        let address = address.to_ascii_uppercase();
        assert!(
            equs.lines().any(|l| {
                let mut words = l.split_whitespace();
                words.next() == Some(name)
                    && words.next().is_some_and(|w| w.eq_ignore_ascii_case("equ"))
                    && words
                        .next()
                        .is_some_and(|w| w.trim_start_matches('#').eq_ignore_ascii_case(&address))
            }),
            "{name} is not at #{address} for BASM"
        );
        checked += 1;
    }
    assert!(checked > 15);
}

#[test]
fn every_kind_of_output_is_built() {
    with_stack(|| {
        let dir = tempdir().unwrap();
        for name in ["mixed.sna", "mixed.dsk", "mixed.bin", "mixed.asm"] {
            let output = dir.path().join(name);
            build(&mixed(), &output).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(fs_err::metadata(&output).unwrap().len() > 0);
        }
        // twice on the same disc
        build(&mixed(), &dir.path().join("mixed.dsk")).unwrap();
    });
}

/// The whole program in an emulator, with the real firmware. It is given by
/// `CPCLIB_BEMU`, the path of bemu.
#[test]
fn mixed_example_in_an_emulator() {
    let Ok(bemu) = std::env::var("CPCLIB_BEMU")
    else {
        eprintln!("skipped: CPCLIB_BEMU does not give the path of bemu");
        return;
    };
    let dir = tempdir().unwrap();
    let sna = dir.path().join("mixed.sna");
    let end = dir.path().join("end.sna");
    let output = sna.clone();
    with_stack(move || build(&mixed(), &output).unwrap_or_else(|e| panic!("{e}")));
    let run = std::process::Command::new(bemu)
        .args(["--sna", sna.as_str(), "--screenshot"])
        .arg(dir.path().join("shots"))
        .args(["--seconds", "4", "--every", "4", "--save-sna", end.as_str()])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");

    let memory = |path: &Utf8Path| {
        let mut sna = cpclib_sna::Snapshot::load(path).unwrap();
        sna.unwrap_memory_chunks().unwrap();
        sna.memory_dump().unwrap()
    };
    let (before, after) = (memory(&sna), memory(&end));
    assert_eq!(
        before[0x38..0x3B],
        after[0x38..0x3B],
        "the interrupts are those of the firmware again"
    );
    // in mode 1, just after the `Ready` of BASIC. The cursor is on the left.
    let printed =
        |memory: &[u8], line: usize| (4..80).any(|x| memory[0xC000 + line * 80 + x + 0x800] != 0);
    for line in [9, 10] {
        assert!(!printed(&before, line), "line {line} is empty at first");
        assert!(printed(&after, line), "line {line} has been printed");
    }
}

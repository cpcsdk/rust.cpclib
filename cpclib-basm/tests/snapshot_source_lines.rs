//! The `SRCL` chunk of the snapshots basm makes: the source line of each
//! address, for an emulator to show the source of what it runs.

use std::sync::Arc;

use cpclib_basm::{BasmArgs, process};
use cpclib_common::clap::Parser;

/// The chunk of a program of two files, made with `extra` options.
fn lines(name: &str, extra: &[&str]) -> Option<Vec<u8>> {
    lines_of(name, "\tinc a : dec a\n", extra)
}

fn lines_of(name: &str, code: &str, extra: &[&str]) -> Option<Vec<u8>> {
    let directory = std::env::temp_dir().join(format!("basm-srcl-{name}-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("lib")).unwrap();
    let source = directory.join("main.asm");
    std::fs::write(
        &source,
        format!("\torg 0x4000\n\trun $\n{code}\tinclude \"lib/end.asm\"\n")
    )
    .unwrap();
    std::fs::write(directory.join("lib/end.asm"), "\n\tret\n").unwrap();
    let output = directory.join("main.sna");
    let mut arguments = vec!["basm", "--snapshot", "-o", output.to_str().unwrap()];
    arguments.extend_from_slice(extra);
    arguments.extend(["-I", directory.to_str().unwrap()]);
    arguments.push(source.to_str().unwrap());
    let args = BasmArgs::parse_from(arguments);
    process(&args, Arc::new(())).expect("assembles");
    let snapshot = cpclib_sna::Snapshot::load(&output.to_str().unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&directory);
    snapshot
        .chunks()
        .iter()
        .find(|chunk| chunk.code().as_str() == "SRCL")
        .map(|chunk| chunk.data().to_vec())
}

#[test]
fn a_snapshot_says_the_line_of_each_address() {
    let chunk = lines("default", &[]).unwrap();
    assert_eq!(chunk[..2], [1, 1]);
    let content = lz4_flex::block::decompress_size_prepended(&chunk[2..]).unwrap();
    let mut expected = vec![2, 0, 8, 0];
    expected.extend(b"main.asm");
    expected.extend([11, 0]);
    expected.extend(b"lib/end.asm");
    expected.extend([3, 0, 0, 0]);
    // the files, the lines, the addresses, the lengths, the pages, the bytes
    expected.extend([0, 0, 0, 0, 1, 0]);
    expected.extend([3, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
    expected.extend([0x00, 0x40, 1, 0, 1, 0]);
    expected.extend([1, 0, 1, 0, 1, 0]);
    expected.extend([0, 0, 0]);
    expected.extend([0x3C, 0x3D, 0xC9]);
    assert_eq!(content, expected);
}

#[test]
fn nochunk_leaves_it_out() {
    assert_eq!(lines("off", &["--nochunk", "SRCL"]), None);
}

#[test]
fn a_long_program_is_packed() {
    let chunk = lines_of("packed", &"\tinc a\n".repeat(2000), &[]).unwrap();
    assert_eq!(chunk[..2], [1, 1]);
    let length = u32::from_le_bytes(chunk[2..6].try_into().unwrap());
    // 12 bytes a row
    assert!(
        length > 24_000 && chunk.len() < 1000,
        "{length} in {}",
        chunk.len()
    );
}

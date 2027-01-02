//! The AMSDOS header of a loaded file is removed, and nothing else is taken for a header

use cpclib_asm::ParserOptions;
use cpclib_asm::file::{load_file, read_source};
use cpclib_common::camino::Utf8PathBuf;

fn write(name: &str, content: &[u8]) -> Utf8PathBuf {
    let path = Utf8PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs_err::write(&path, content).unwrap();
    path
}

/// What `load_file` keeps, and whether it has removed a header
fn load(path: &Utf8PathBuf) -> (Vec<u8>, bool) {
    let (content, header) = load_file(path.as_path(), &ParserOptions::default()).unwrap();
    (content.into(), header.is_some())
}

#[test]
fn a_source_with_an_unlucky_length_is_still_a_source() {
    // the spaces are read as a length of 0x2020
    let source = " ".repeat(0x2020 + 128);
    let path = write("unlucky.asm", source.as_bytes());
    assert_eq!(load(&path), (source.clone().into_bytes(), false));
    assert_eq!(
        read_source(&path, &ParserOptions::default()).unwrap(),
        source
    );
}

#[test]
fn null_bytes_are_not_a_header() {
    let path = write("null.bin", &[0; 128]);
    assert_eq!(load(&path), (vec![0; 128], false));
}

/// Orgams writes anything in place of the name
#[test]
fn the_header_of_orgams_is_removed() {
    let path = Utf8PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../cpclib-bndbuild/tests/orgams/cpcfolder/BIP");
    let content = fs_err::read(&path).unwrap();
    assert_eq!(load(&path), (content[128..].to_vec(), true));

    // one wrong byte, and it is not a header
    let mut wrong = content;
    wrong[30] ^= 1;
    let path = write("wrong.bin", &wrong);
    assert_eq!(load(&path), (wrong, false));
}

//! The catalogue and the files of a standard DSK, which the parser converts to an extended one.

use cpclib_disc::edsk::ExtendedDsk;

/// A standard DSK ("MV - CPC") is read as the extended one it converts to: its track size for
/// every track, its sectors 128 << N bytes.
#[test]
fn a_standard_dsk_is_read() {
    use cpclib_amsdos::AmsdosManagerNonMut;
    use cpclib_disc::edsk::Head;

    for path in ["../cpclib-basic/tests/TEST-CAT.DSK", "../cpclib-catalog/tests/discs/BLOCUS/SRC.DSK"] {
        let bytes = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
        assert!(bytes.starts_with(b"MV - CPC"), "{path}: a standard image");
        let disc = ExtendedDsk::from_buffer(&bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
        let catalog = AmsdosManagerNonMut::new_from_disc(&disc, Head::A).catalog().unwrap().to_amsdos_catalog();
        assert!(!catalog.is_empty(), "{path}: its files");
        let first = catalog[0].file_name();
        let file = AmsdosManagerNonMut::new_from_disc(&disc, Head::A).get_file(*first).unwrap();
        assert!(file.is_some_and(|file| !file.header_and_content().is_empty()), "{path}: a file read");
    }
}

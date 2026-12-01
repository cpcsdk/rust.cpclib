//! Paths and URIs for tests that must name a file the same way on every
//! system: `/shadebobs.asm` is absolute on unix but not on Windows (no
//! drive), where its `file:///shadebobs.asm` URI then has no file path at
//! all. The same helpers as the library's own `test_support`, which
//! integration tests cannot reach.

use std::path::PathBuf;

use tower_lsp::lsp_types::Url;

/// `rel` (`/`-separated) as an absolute path on this system: `/rel` on unix,
/// `C:\rel` on Windows. The file need not exist.
pub fn abs(rel: &str) -> PathBuf {
    #[cfg(windows)]
    let mut path = PathBuf::from("C:\\");
    #[cfg(not(windows))]
    let mut path = PathBuf::from("/");
    path.extend(rel.split('/'));
    path
}

/// The `file://` URI of [`abs`]`(rel)`.
pub fn file_uri(rel: &str) -> Url {
    Url::from_file_path(abs(rel)).expect("an absolute path")
}

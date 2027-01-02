#![recursion_limit = "256"]

// `pub`, not `mod`: an external consumer driving code intelligence
// directly (e.g. an MCP server) needs `AssemblyAnalyzer` and its per-feature
// return types (`basm::cycles::SelectionCycleCount`, etc.), same as
// `bndbuild` below already is for the same reason.
pub mod basm;
pub mod bndbuild;
pub mod common;
mod c;
mod csl;
mod fileformat;
mod locomotive;
mod server;

/// Paths and URIs for tests that must name a file the same way on every
/// system: `/demo/main.asm` is absolute on unix but not on Windows (no drive),
/// where its `file:///demo/main.asm` URI then has no file path at all.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;

    use tower_lsp::lsp_types::Url;

    /// `rel` (`/`-separated) as an absolute path on this system: `/rel` on
    /// unix, `C:\rel` on Windows. The file need not exist.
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
}

pub use common::config;
pub use server::CpcLspBackend;

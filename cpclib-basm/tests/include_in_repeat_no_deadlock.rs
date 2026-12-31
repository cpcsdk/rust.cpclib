//! Includes whose name holds a variable must not block the assembler.
//!
//! When basm is built with the parallel preparation of the tokens (the
//! `rayon` feature of cpclib-asm and of cpclib-tokens, as in a build of the
//! whole workspace), each token of a listing is prepared by a worker, under
//! the lock of the assembler's state. The name of
//! `include "included_{{count}}.asm"` cannot be built there when the variable
//! is not known, and the error tells which symbol is the closest: a search
//! through the symbols that was itself parallel. A worker in the middle of
//! that search could take another token of the listing, wait for the lock,
//! and never come back to the search: the worker holding the lock waited for
//! it for ever. `good_repeat_include2.asm` blocked about one run in ten.
//!
//! Built without that feature (basm alone), nothing is parallel and this test
//! cannot fail.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use cpclib_basm::{BasmArgs, process};
use cpclib_common::clap::Parser;

#[test]
fn includes_named_by_a_variable_do_not_block_basm() {
    let directory = camino_tempfile::tempdir().expect("Unable to build temporary directory");
    let output = directory.path().join("out.bin");
    let listing = directory.path().join("out.lst");

    let (done, wait) = mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..200 {
            let args = BasmArgs::parse_from([
                "basm",
                "-I",
                "tests/asm/",
                "-i",
                "-o",
                output.as_str(),
                "--lst",
                listing.as_str(),
                "good_repeat_include2.asm"
            ]);
            if let Err(error) = process(&args, Arc::new(())) {
                let _ = done.send(Err(error.to_string()));
                return;
            }
        }
        let _ = done.send(Ok(()));
    });

    match wait.recv_timeout(Duration::from_secs(240)) {
        Ok(Ok(())) => {},
        Ok(Err(error)) => panic!("{error}"),
        Err(_) => panic!("basm is blocked")
    }
}

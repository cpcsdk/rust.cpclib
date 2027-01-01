//! basm's `--no-brk-labels`: labels named `BRK...` are breakpoints (as in
//! rasm) unless it is given.

use std::sync::Arc;

use cpclib_basm::{BasmArgs, process};
use cpclib_common::clap::Parser;

/// The breakpoints of a program with a `brk_` label and a `BREAKPOINT`,
/// assembled with `extra` options.
fn breakpoints(name: &str, extra: &[&str]) -> Vec<(u16, Option<String>)> {
    let directory = std::env::temp_dir().join(format!("basm-brk-labels-{name}-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&directory);
    let source = directory.join("main.asm");
    std::fs::write(&source, "\torg 0x4000\nbrk_here\n\tinc a\n\tbreakpoint\n\tret\n").unwrap();
    let output = directory.join("main.bin");
    let mut arguments = vec!["basm", "-o", output.to_str().unwrap()];
    arguments.extend_from_slice(extra);
    arguments.push(source.to_str().unwrap());
    let args = BasmArgs::parse_from(arguments);
    let (env, _) = process(&args, Arc::new(())).expect("assembles");
    env.assembled_breakpoints().into_iter().map(|b| (b.address, b.name)).collect()
}

#[test]
fn brk_labels_are_breakpoints_by_default() {
    assert_eq!(
        breakpoints("default", &[]),
        vec![(0x4001, None), (0x4000, Some("brk_here".to_owned()))]
    );
}

#[test]
fn no_brk_labels_turns_them_off() {
    assert_eq!(breakpoints("off", &["--no-brk-labels"]), vec![(0x4001, None)]);
}

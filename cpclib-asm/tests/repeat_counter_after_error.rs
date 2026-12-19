//! A loop abandoned on an error must not leave its counter defined.
//!
//! A crunched section defers the errors of its content that a later pass may
//! solve (an unknown symbol). When that content was a `REPEAT`/`FOR` with a
//! counter, the counter stayed defined, and the next pass stopped on
//! "Counter {c} already exists": the real error (here a counter written `c`
//! instead of `{c}`) was never reported.

fn error_of(code: &str) -> String {
    match cpclib_asm::assemble(code) {
        Ok(bin) => panic!("the assembling must fail, got {bin:?}"),
        Err(e) => format!("{e}")
    }
}

#[test]
fn a_repeat_inside_a_crunched_section_assembles() {
    let plain = cpclib_asm::assemble("org 0x4000\n repeat 40, c\n db {c}/8\n rend\n")
        .unwrap_or_else(|e| panic!("assemble failed: {e}"));
    let crunched =
        cpclib_asm::assemble("org 0x4000\n LZSA2\n repeat 40, c\n db {c}/8\n rend\n LZCLOSE\n")
            .unwrap_or_else(|e| panic!("assemble failed: {e}"));
    assert_eq!(plain.len(), 40);
    assert!(!crunched.is_empty() && crunched.len() < plain.len(), "{crunched:?}");
}

#[test]
fn a_failed_repeat_in_a_crunched_section_reports_its_real_error() {
    let msg = error_of("org 0x4000\n LZSA2\n repeat 4, c\n db c\n rend\n LZCLOSE\n");
    assert!(!msg.contains("already exists"), "{msg}");
    assert!(msg.contains("Unknown symbol"), "{msg}");
}

#[test]
fn a_failed_for_in_a_crunched_section_reports_its_real_error() {
    let msg = error_of("org 0x4000\n LZSA2\n for c, 1, 4\n db c\n endfor\n LZCLOSE\n");
    assert!(!msg.contains("already exists"), "{msg}");
    assert!(msg.contains("Unknown symbol"), "{msg}");
}

/// The case met in practice: the failing token is an `INCBIN`, whose
/// arguments are needed at once. The section then fails in the first pass,
/// its error is deferred, and the second pass used to stop on the counter.
#[test]
fn a_failed_incbin_in_a_repeat_in_a_crunched_section_reports_its_real_error() {
    let dir = std::env::temp_dir();
    let data = dir.join(format!("cpclib_repeat_counter_{}.bin", std::process::id()));
    std::fs::write(&data, [0u8; 256]).unwrap();
    let fname = data.to_str().unwrap().replace('\\', "/");

    let ok = cpclib_asm::assemble(&format!(
        "org 0x4000\n LZSA2\n repeat 4, c\n incbin \"{fname}\", ({{c}}-1)*64, 64\n rend\n LZCLOSE\n"
    ));
    let msg = match cpclib_asm::assemble(&format!(
        "org 0x4000\n LZSA2\n repeat 4, c\n incbin \"{fname}\", (c-1)*64, 64\n rend\n LZCLOSE\n"
    )) {
        Ok(bin) => format!("unexpected success: {bin:?}"),
        Err(e) => format!("{e}")
    };
    let _ = std::fs::remove_file(&data);

    ok.unwrap_or_else(|e| panic!("assemble failed: {e}"));
    assert!(!msg.contains("already exists"), "{msg}");
    assert!(msg.contains("Unknown symbol"), "{msg}");
}

/// Outside of a crunched section too: the same loop can be assembled again
/// (next pass) without tripping on its own counter.
#[test]
fn a_failed_repeat_reports_its_real_error() {
    let msg = error_of("org 0x4000\n repeat 4, c\n db c\n rend\n");
    assert!(!msg.contains("already exists"), "{msg}");
    assert!(msg.contains("Unknown symbol"), "{msg}");
}

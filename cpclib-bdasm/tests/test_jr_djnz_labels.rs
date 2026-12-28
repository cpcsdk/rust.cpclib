//! Regression test for JR/DJNZ label injection, after
//! `resolve_jr_djnz_target`'s arithmetic moved out of this crate and into
//! `cpclib_asm::disass` as a shared function, with `cpclib-bdasm` now calling
//! it instead of carrying its own copy.
//!
//! The bytes below reproduce the `DEC SP ; JR NZ,e ; JR C,e ; JR NZ,e`
//! sequence that opens `test_no_origin.asm` (from line 34 on) - an existing
//! fixture that already contains `JR NZ, label_005f`. Reproducing just that
//! sequence and checking the same line comes out unchanged is enough to show
//! the extraction moved the arithmetic without moving the behaviour.
use cpclib_bdasm::{BdAsmCli, process};
use cpclib_common::camino::Utf8PathBuf;
use fs_err as fs;
use tempfile::TempDir;

#[test]
fn jr_and_djnz_label_injection_is_unchanged_by_the_extraction() {
    let temp_dir = TempDir::new().unwrap();
    let input_path = temp_dir.path().join("jr_targets.bin");
    let output_path = temp_dir.path().join("jr_targets.asm");

    // DEC SP ; JR NZ,+92 ; JR C,+50 ; JR NZ,+74 - targets 0x5f, 0x37, 0x51,
    // exactly the addresses `test_no_origin.asm` names `label_005f`,
    // `label_0037` and `label_0051`. Padded with NOPs past those targets: a
    // label is only generated for an address inside the disassembled
    // binary's own range (`BdAsmEnv::valid_range`), same as the fixture's
    // much larger source binary.
    let mut program = vec![0x3B, 0x20, 0x5C, 0x38, 0x32, 0x20, 0x4A];
    program.resize(0x60, 0x00);
    fs::write(&input_path, &program).unwrap();

    let cli = BdAsmCli {
        input: Utf8PathBuf::from_path_buf(input_path).unwrap(),
        origin: None,
        data_bloc: Vec::new(),
        label: Vec::new(),
        skip: None,
        length: None,
        compress: false,
        output: Some(Utf8PathBuf::from_path_buf(output_path.clone()).unwrap()),
        save_control: None,
        control: None,
        detect_cpc_strings: false,
        verbose: false
    };

    process(&cli, &()).unwrap();

    let disasm = fs::read_to_string(&output_path).unwrap();

    // The exact lines `test_no_origin.asm` already has (36-38) - unchanged by
    // moving the arithmetic into `cpclib_asm::disass`.
    assert!(
        disasm
            .lines()
            .any(|line| line.trim() == "JR NZ, label_005f"),
        "{disasm}"
    );
    assert!(
        disasm.lines().any(|line| line.trim() == "JR C, label_0037"),
        "{disasm}"
    );
    assert!(
        disasm
            .lines()
            .any(|line| line.trim() == "JR NZ, label_0051"),
        "{disasm}"
    );
}

/// What is disassembled assembles back into the same bytes, relative jumps
/// included: backwards and forwards, far from address 0.
///
/// To put a label on each target the listing is assembled, and the
/// disassembler gives a relative jump the offset from its own address where
/// the assembler reads an address: taken as it was, `JR -6` at &8006 was a
/// jump to address -6, which the assembler refuses since it checks the
/// distance (it used to assemble a displacement of 0, unnoticed).
#[test]
fn relative_jumps_far_from_address_0_assemble_back() {
    let temp_dir = TempDir::new().unwrap();
    let input_path = temp_dir.path().join("jumps.bin");
    let output_path = temp_dir.path().join("jumps.asm");

    #[rustfmt::skip]
    let program = vec![
        0x06, 0x10,       // 8000 LD B, &10
        0x3C,             // 8002 INC A
        0x10, 0xFD,       // 8003 DJNZ &8002
        0x28, 0x04,       // 8005 JR Z, &800B
        0x38, 0xF7,       // 8007 JR C, &8000
        0x18, 0xFE,       // 8009 JR &8009
        0x30, 0xF3,       // 800B JR NC, &8000
        0x20, 0x00,       // 800D JR NZ, &800F
        0xC9              // 800F RET
    ];
    fs::write(&input_path, &program).unwrap();

    let cli = BdAsmCli {
        input: Utf8PathBuf::from_path_buf(input_path).unwrap(),
        origin: Some(0x8000),
        data_bloc: Vec::new(),
        label: Vec::new(),
        skip: None,
        length: None,
        compress: false,
        output: Some(Utf8PathBuf::from_path_buf(output_path.clone()).unwrap()),
        save_control: None,
        control: None,
        detect_cpc_strings: false,
        verbose: false
    };

    process(&cli, &()).unwrap();

    let disasm = fs::read_to_string(&output_path).unwrap();
    for jump in [
        "DJNZ label_8002",
        "JR Z, label_800b",
        "JR C, label_8000",
        "JR NC, label_8000",
        "JR NZ, label_800f"
    ] {
        assert!(
            disasm.lines().any(|line| line.trim() == jump),
            "{jump}\n{disasm}"
        );
    }
    let assembled = cpclib_asm::assemble(&disasm).unwrap_or_else(|e| panic!("{e}\n{disasm}"));
    assert_eq!(assembled, program, "{disasm}");
}

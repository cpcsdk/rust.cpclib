#[test]
fn assemble_simple_db() {
    let code = "org 0\n db 1,2,3,4\n";
    let bytes = cpclib_asm::assemble(code).expect("assemble failed");
    assert_eq!(bytes, vec![1u8, 2, 3, 4]);
}

/// BIT n,(IX+d) has eight encodings (DD CB d 40..7F, all doing the same):
/// the documented one by default, the others with the register of RES and SET.
#[test]
fn assemble_bit_indexed_every_encoding() {
    let assemble = |code: &str| cpclib_asm::assemble(&format!(" org 0\n {code}\n")).expect(code);
    assert_eq!(assemble("bit 0,(ix+5)"), vec![0xDD, 0xCB, 0x05, 0x46]);
    for (code, register) in ["b", "c", "d", "e", "h", "l", "", "a"].iter().enumerate() {
        if register.is_empty() {
            continue;
        }
        for bit in 0..8u8 {
            assert_eq!(
                assemble(&format!("bit {bit},(ix+5),{register}")),
                vec![0xDD, 0xCB, 0x05, 0x40 | (bit << 3) | code as u8]
            );
            assert_eq!(
                assemble(&format!("BIT {bit},(IY-3),{}", register.to_uppercase())),
                vec![0xFD, 0xCB, 0xFD, 0x40 | (bit << 3) | code as u8]
            );
        }
    }
    // RES and SET keep their copy
    assert_eq!(assemble("res 1,(ix+5),c"), vec![0xDD, 0xCB, 0x05, 0x89]);
    assert_eq!(assemble("set 7,(iy+0),a"), vec![0xFD, 0xCB, 0x00, 0xFF]);
    // no third operand without an index
    assert!(cpclib_asm::assemble(" org 0\n bit 0,(hl),b\n").is_err());
    assert!(cpclib_asm::assemble(" org 0\n bit 0,c,b\n").is_err());
}

/// A relative jump too far is an error, also when everything is known at
/// the first pass (it was assembled with a displacement of 0).
#[test]
fn assemble_relative_jump_too_far_is_an_error() {
    for code in ["jr &14", "djnz &14", "jr nz,&4100", "jr &3F00", "jr $+200"] {
        let result = cpclib_asm::assemble(&format!(" org &4000\n {code}\n"));
        assert!(result.is_err(), "{code}: {result:?}");
    }
    let assemble = |code: &str| cpclib_asm::assemble(code).expect(code);
    assert_eq!(assemble(" org &4000\n jr &4081\n"), vec![0x18, 0x7F]);
    assert_eq!(assemble(" org &4000\n jr &3F82\n"), vec![0x18, 0x80]);
    assert_eq!(assemble(" org &4000\n djnz $\n"), vec![0x10, 0xFE]);
    // a forward label, known at the second pass only
    assert_eq!(
        assemble(" org &4000\n jr z,after\n nop\nafter\n ret\n"),
        vec![0x28, 0x01, 0x00, 0xC9]
    );
    let far = format!(" org &4000\n jr after\n defs 200\nafter\n ret\n");
    assert!(cpclib_asm::assemble(&far).is_err());
}

/// A relative jump to a label known before it costs no pass: one is added
/// only when the jump cannot be computed at the first pass.
#[test]
fn assemble_relative_jump_backwards_in_one_pass() {
    fn passes(code: &str) -> usize {
        let options = cpclib_asm::EnvOptions::default();
        let builder = options.parse_options().clone().context_builder();
        let tokens = cpclib_asm::parser::parse_z80_with_context_builder(code, builder).expect(code);
        let (_, env) =
            cpclib_asm::assembler::visit_tokens_all_passes_with_options(&tokens, options)
                .unwrap_or_else(|_| panic!("{code}"));
        env.pass().nb_passes().unwrap()
    }
    let plain = passes(" org &4000\n nop\n ret\n");
    assert_eq!(plain, 1);
    assert_eq!(passes(" org &4000\nbefore\n nop\n jr before\n"), plain);
    assert_eq!(
        passes(" org &4000\nbefore\n nop\n jr nz,before\n djnz before\n"),
        plain
    );
    assert_eq!(passes(" org &4000\n jr &4010\n djnz $\n jr $+2\n"), plain);
    // a label after the jump needs one more
    assert_eq!(
        passes(" org &4000\n jr after\n nop\nafter\n ret\n"),
        plain + 1
    );
}

/// Every `DD CB d xx` and `FD CB d xx` disassembles into a source that
/// assembles back into the same four bytes: the eight encodings of
/// `BIT n,(IX+d)` are told apart.
#[test]
fn disassemble_indexed_bit_operations_assemble_back() {
    fn source_of(bytes: &[u8]) -> String {
        use cpclib_asm::preamble::ListingExt;
        let listing = cpclib_asm::disass::disassemble(bytes);
        listing
            .listing()
            .iter()
            .map(|token| format!(" {token}\n"))
            .collect()
    }
    for prefix in [0xDDu8, 0xFD] {
        for opcode in 0..=255u8 {
            let bytes = [prefix, 0xCB, 0x05, opcode];
            let source = source_of(&bytes);
            let back = cpclib_asm::assemble(&format!(" org 0\n{source}"))
                .unwrap_or_else(|e| panic!("{bytes:02X?} {source:?}: {e}"));
            assert_eq!(back, bytes, "{source:?}");
        }
    }
    let source = source_of(&[0xDD, 0xCB, 0x05, 0x40]);
    assert!(
        source.to_uppercase().contains("BIT") && source.to_uppercase().trim_end().ends_with('B'),
        "{source:?}"
    );
}

/// JR has four conditions: NZ, Z, NC, C. The four others (PO, PE, P, M) are
/// those of JP and CALL only. `jr po` was assembled as `jr nz` (and pe as z,
/// p as nc, m as c): the bit that tells them apart falls on a bit that the
/// opcode of JR already has.
#[test]
fn assemble_jr_refuses_the_conditions_it_does_not_have() {
    for flag in ["po", "pe", "p", "m"] {
        for code in [format!("jr {flag}, $"), format!("jr {flag}, &4010")] {
            let result = cpclib_asm::assemble(&format!(" org &4000\n {code}\n"));
            assert!(result.is_err(), "{code}: {result:?}");
        }
    }
    let assemble = |code: &str| cpclib_asm::assemble(code).expect(code);
    for (flag, opcode) in [("nz", 0x20), ("z", 0x28), ("nc", 0x30), ("c", 0x38)] {
        assert_eq!(
            assemble(&format!(" org &4000\n jr {flag}, &4010\n")),
            vec![opcode, 0x0E],
            "{flag}"
        );
    }
}

/// The mistake is told when the source is read, on the flag, before anything
/// is assembled. JP, CALL and JQ take the eight conditions.
#[test]
fn parse_jr_refuses_the_conditions_it_does_not_have() {
    for flag in ["po", "pe", "p", "m", "PO", "Pe"] {
        let code = format!(" org &4000\n jr {flag}, &4010\n");
        let error = match cpclib_asm::parser::parse_z80_str(code.as_str()) {
            Ok(_) => panic!("{code} is read without an error"),
            Err(error) => error.to_string()
        };
        assert!(error.contains("JR: wrong flag"), "{code}: {error}");
        assert!(error.contains("NZ, Z, NC or C"), "{code}: {error}");
    }
    for flag in ["nz", "z", "nc", "c"] {
        let code = format!(" org &4000\n jr {flag}, &4010\n");
        assert!(
            cpclib_asm::parser::parse_z80_str(code.as_str()).is_ok(),
            "{code}"
        );
    }
    for mnemonic in ["jp", "call", "jq"] {
        for flag in ["nz", "z", "nc", "c", "po", "pe", "p", "m"] {
            let code = format!(" org &4000\n {mnemonic} {flag}, &4010\n");
            assert!(
                cpclib_asm::parser::parse_z80_str(code.as_str()).is_ok(),
                "{code}"
            );
        }
    }
}

/// A JR built as a token (not read from a source) is not seen by the parser:
/// the assembler refuses it too.
#[test]
fn assemble_a_jr_token_refuses_the_conditions_it_does_not_have() {
    use cpclib_asm::implementation::tokens::TokenExt;
    use cpclib_asm::{DataAccess, Expr, FlagTest, Mnemonic, Token};

    let jr = |flag| {
        Token::OpCode(
            Mnemonic::Jr,
            Some(DataAccess::FlagTest(flag)),
            Some(DataAccess::Expression(Expr::Value(0x10))),
            None
        )
    };
    for flag in [FlagTest::PO, FlagTest::PE, FlagTest::P, FlagTest::M] {
        let result = jr(flag).to_bytes();
        let error = result.as_ref().expect_err("refused").to_string();
        assert!(error.contains("JR cannot take"), "{flag}: {error}");
        assert!(jr(flag).number_of_bytes().is_err(), "{flag}");
    }
    assert_eq!(jr(FlagTest::NZ).to_bytes().unwrap(), vec![0x20, 0x0E]);
    assert_eq!(jr(FlagTest::C).to_bytes().unwrap(), vec![0x38, 0x0E]);
}

/// JQ is JR when its target is near and JP otherwise. With a condition JR
/// does not have, it can only be JP, however near the target.
#[test]
fn assemble_jq_is_a_jp_for_the_conditions_jr_does_not_have() {
    let assemble = |code: &str| cpclib_asm::assemble(code).expect(code);
    for (flag, opcode) in [("po", 0xE2), ("pe", 0xEA), ("p", 0xF2), ("m", 0xFA)] {
        assert_eq!(
            assemble(&format!(" org &4000\n jq {flag}, &4010\n")),
            vec![opcode, 0x10, 0x40],
            "{flag}"
        );
        // backwards, forwards to a label, and too far for a JR anyway
        assert_eq!(
            assemble(&format!(" org &4000\nbefore\n nop\n jq {flag}, before\n")),
            vec![0x00, opcode, 0x00, 0x40],
            "{flag}"
        );
        assert_eq!(
            assemble(&format!(
                " org &4000\n jq {flag}, after\n nop\nafter\n ret\n"
            )),
            vec![opcode, 0x04, 0x40, 0x00, 0xC9],
            "{flag}"
        );
        assert_eq!(
            assemble(&format!(" org &4000\n jq {flag}, &8000\n")),
            vec![opcode, 0x00, 0x80],
            "{flag}"
        );
    }
    // unchanged for the others: near is a JR, far a JP
    for (flag, jr, jp) in [
        ("nz", 0x20, 0xC2),
        ("z", 0x28, 0xCA),
        ("nc", 0x30, 0xD2),
        ("c", 0x38, 0xDA)
    ] {
        assert_eq!(
            assemble(&format!(" org &4000\n jq {flag}, &4010\n")),
            vec![jr, 0x0E],
            "{flag}"
        );
        assert_eq!(
            assemble(&format!(" org &4000\n jq {flag}, &8000\n")),
            vec![jp, 0x00, 0x80],
            "{flag}"
        );
    }
    assert_eq!(assemble(" org &4000\n jq &4010\n"), vec![0x18, 0x0E]);
    assert_eq!(assemble(" org &4000\n jq &8000\n"), vec![0xC3, 0x00, 0x80]);
}

/// `(ix)` does not exist but in `jp (ix)`: elsewhere it is a fake instruction,
/// assembled as `(ix+0)` with a warning. `ld l,(ix)` was assembled without the
/// byte of the displacement (as was `ld (ix),5`), so that the Z80 took the next
/// one for it.
#[test]
fn assemble_an_index_register_without_displacement() {
    let mut codes = vec!["ld (IX), 5".to_owned(), "ld (IX), value".to_owned()];
    for register in ["a", "b", "c", "d", "e", "h", "l"] {
        codes.push(format!("ld {register}, (IX)"));
        codes.push(format!("ld (IX), {register}"));
    }
    for mnemonic in [
        "add a,", "adc a,", "sbc a,", "sub", "and", "xor", "or", "cp", "inc", "dec"
    ] {
        codes.push(format!("{mnemonic} (IX)"));
    }
    for mnemonic in ["rlc", "rrc", "rl", "rr", "sla", "sra", "sll", "srl"] {
        codes.push(format!("{mnemonic} (IX)"));
    }
    for mnemonic in ["bit", "res", "set"] {
        codes.push(format!("{mnemonic} 3, (IX)"));
    }
    let assemble = |code: &str| {
        let source = format!("value equ 7\n org &4000\n {code}\n");
        cpclib_asm::assemble(&source).unwrap_or_else(|e| panic!("{code}: {e}"))
    };
    let is_fake = |code: &str| {
        let listing = cpclib_asm::parser::parse_z80_str(format!(" {code}\n")).expect("a source");
        listing
            .iter()
            .next()
            .expect("a token")
            .is_fake_instruction()
    };
    for code in &codes {
        for register in ["ix", "iy"] {
            let short = code.replace("IX", register);
            let long = code.replace("IX", &format!("{register}+0"));
            assert_eq!(assemble(&short), assemble(&long), "{short}");
            assert!(is_fake(&short), "{short}");
            assert!(!is_fake(&long), "{long}");
        }
    }
    assert_eq!(assemble("ld l, (ix)"), [0xDD, 0x6E, 0x00]);
    assert_eq!(assemble("ld (iy), 5"), [0xFD, 0x36, 0x00, 0x05]);
    // the one instruction that has no displacement
    assert_eq!(assemble("jp (ix)"), [0xDD, 0xE9]);
    assert!(!is_fake("jp (ix)"));
}

/// The same for the tokens that are not read from a source.
#[test]
fn assemble_a_ld_token_with_an_index_register_without_displacement() {
    use cpclib_asm::preamble::*;
    let ix = || DataAccess::MemoryIndexRegister16(IndexRegister16::Ix);
    let assemble = |to: DataAccess, from: DataAccess| {
        let token = Token::OpCode(Mnemonic::Ld, Some(to), Some(from), None);
        token.to_bytes().expect("a LD")
    };
    assert_eq!(
        assemble(DataAccess::Register8(Register8::L), ix()),
        [0xDD, 0x6E, 0x00]
    );
    assert_eq!(
        assemble(ix(), DataAccess::Register8(Register8::L)),
        [0xDD, 0x75, 0x00]
    );
    assert_eq!(
        assemble(ix(), DataAccess::Expression(5.into())),
        [0xDD, 0x36, 0x00, 0x05]
    );
}

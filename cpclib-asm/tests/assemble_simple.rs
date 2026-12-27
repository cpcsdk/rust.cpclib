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

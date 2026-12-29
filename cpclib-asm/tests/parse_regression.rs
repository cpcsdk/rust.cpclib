use std::ops::Deref;

use cpclib_asm::parser::ParserContext;
use cpclib_asm::preamble::*;
use cpclib_common::winnow;
use cpclib_common::winnow::combinator::terminated;
use winnow::Parser;

#[test]
fn test_while_block_parsing() {
    let code = r#"
        org &8000
        counter db 0
        WHILE counter < 10
            counter db counter+1
        WEND
    "#;
    let result = cpclib_asm::assemble(code);
    assert!(result.is_ok(), "WHILE/WEND block should parse correctly");
}

#[test]
fn test_forbidden_label_rejected() {
    let code = r#"
        WHILE:
            db 1
        ENDW
    "#;
    let result = cpclib_asm::assemble(code);
    assert!(result.is_err(), "Label 'WHILE' should be forbidden");
}

fn ctx_and_span(code: &'static str) -> (Box<ParserContext>, Z80Span) {
    let mut ctx = Box::new(ParserContextBuilder::default().build(code));
    ctx.context_name = Some("TEST".into());
    let span = Z80Span::new_extra(code, ctx.deref());
    (ctx, span)
}

#[test]
fn regression_ld_memory_ix() {
    let (_ctx_, span) = ctx_and_span("ld a, (ix)");
    // `(ix)` is a fake instruction, assembled as `(ix+0)`
    let token = parse_token(&mut span.into()).unwrap();
    assert!(token.is_fake_instruction());
    assert_eq!(
        token.warning_token().to_token().into_owned(),
        Token::OpCode(
            Mnemonic::Ld,
            Some(DataAccess::Register8(Register8::A)),
            Some(DataAccess::IndexRegister16WithIndex(
                IndexRegister16::Ix,
                BinaryOperation::Add,
                Expr::Value(0)
            )),
            None
        )
    );
}

#[test]
fn regression_ld_memory() {
    let (_ctx_, span) = ctx_and_span("ld a, (data.y)");
    assert_eq!(
        parse_token(&mut span.into())
            .unwrap()
            .to_token()
            .into_owned(),
        Token::OpCode(
            Mnemonic::Ld,
            Some(DataAccess::Register8(Register8::A)),
            Some(DataAccess::Memory(Expr::Label("data.y".into()))),
            None
        )
    );

    let bytes = assemble("ld a, (0x1234)").unwrap();
    assert_eq!(3, bytes.len());
    assert_eq!(&bytes, &[0x3A, 0x34, 0x12]);

    let bytes = assemble("org 0x1234:data:.y:ld a, (data.y)").unwrap();
    assert_eq!(3, bytes.len());
    assert_eq!(&bytes, &[0x3A, 0x34, 0x12]);

    let bytes = assemble("org 0x1234:data:.y:ld a, (data.y)   ; comment").unwrap();
    assert_eq!(&bytes, &[0x3A, 0x34, 0x12]);
    assert_eq!(3, bytes.len());
}

#[test]
fn test_regression1() {
    let mut listing = Listing::new();

    let code = "	; Get source and destination address. Note that high byte destination should not been usefull
    pop hl
    pop de";

    let res = listing.add_code(code);
    println!("{:?}", res);
    assert!(res.is_ok());

    let mut listing = Listing::new();

    let code = "	
	; Get source and destination address. Note that high byte destination should not been usefull
    pop hl
    pop de";

    let res = listing.add_code(code);
    println!("{:?}", res);
    assert!(res.is_ok());

    let mut listing = Listing::new();

    let code = "
    ; Get source and destination address. Note that high byte destination should not been usefull
    pop hl
    pop de
    ";

    let res = listing.add_code(code);
    println!("{:?}", res);
    assert!(res.is_ok());
}

#[test]
fn expr_negative_regression() {
    let (_ctx_, span) = ctx_and_span("18");
    assert_eq!(
        expr2(&mut span.into()).unwrap().to_expr().into_owned(),
        Expr::Value(18)
    );

    let (_ctx_, span) = ctx_and_span("-18");
    assert_eq!(
        expr2(&mut span.into()).unwrap().to_expr().into_owned(),
        Expr::Value(-18)
    );
}

#[test]
fn db_negative_regression() {
    let code = "	db 18";
    let listing = parse_z80_str(code).unwrap();
    assert_eq!(listing.len(), 1);
    match listing[0].to_token().as_ref() {
        Token::Defb(v) => {
            assert_eq!(v[0].to_expr().into_owned(), Expr::Value(18))
        },
        _ => panic!()
    }

    let code = "	db -18";
    let listing = parse_z80_str(code).unwrap();
    assert_eq!(listing.len(), 1);
    match listing[0].to_token().as_ref() {
        Token::Defb(v) => {
            assert_eq!(v[0].to_expr().into_owned(), Expr::Value(-18))
        },
        _ => panic!()
    }
}

#[test]
fn macro_args1() {
    let code = "
	MACRO CRC32XOR x1,x2,x3,x4
	rr b
	jr nc,@nextBit
	  ld a,e
	  xor x1
	  ld e,a
	  ld a,d
	  xor x2
	  ld d,a
	  ld a,l
	  xor x3
	  ld l,a
	  ld a,h
	  xor x4
	  ld h,a
@nextBit
  MEND
	";
    let listing = dbg!(parse_z80_str(code).unwrap());
    assert_eq!(listing.len(), 1);
    let token = listing.get(0).unwrap();
    assert_eq!(token.macro_definition_name(), "CRC32XOR");
    assert_eq!(token.macro_definition_arguments().len(), 4);
}

#[test]
fn macro_args_single() {
    let code = "1";
    let (_ctx_, span) = ctx_and_span(code);
    let arg = dbg!(parse_macro_arg.parse(span.into())).unwrap();

    assert_eq!(arg.to_macro_param(), MacroParam::RawArgument("1".into()))
}

#[test]
fn macro_args_list_1() {
    let code = "[1]";
    let (_ctx_, span) = ctx_and_span(code);
    let arg = dbg!(parse_macro_arg.parse(span.into())).unwrap();

    assert_eq!(
        arg.to_macro_param(),
        MacroParam::List(vec![Box::new(MacroParam::RawArgument("1".into()))])
    )
}

#[test]
fn macro_args_list_2() {
    let code = "[1, 3]";
    let (_ctx_, input) = ctx_and_span(code);
    let arg = dbg!(parse_macro_arg.parse(input.into())).unwrap();

    assert_eq!(
        arg.to_macro_param(),
        MacroParam::List(vec![
            Box::new(MacroParam::RawArgument("1".into())),
            Box::new(MacroParam::RawArgument("3".into())),
        ])
    )
}

#[test]
fn macro_args_list_3() {
    let code = "[1, ,3]";
    let (_ctx_, span) = ctx_and_span(code);
    let arg = dbg!(parse_macro_arg.parse(span.into())).unwrap();

    assert_eq!(
        arg.to_macro_param(),
        MacroParam::List(vec![
            Box::new(MacroParam::RawArgument("1".into())),
            Box::new(MacroParam::RawArgument("".into())),
            Box::new(MacroParam::RawArgument("3".into())),
        ])
    )
}

#[test]
fn regression_akm1() {
    let input = "IFDEF PLY_CFG_UseEffect_ArpeggioTable      ;CONFIG SPECIFIC
    ld de,PLY_AKM_PtArpeggios + PLY_AKM_Offset1b
    ldi
    ldi
                            ELSE
                            inc hl
                            inc hl
                            ENDIF";

    let (_ctx_, input) = ctx_and_span(input);

    let bin = dbg!((terminated(parse_conditional, my_space0)).parse(input.into()));
    assert!(bin.is_ok());
    dbg!(bin.unwrap().to_token());
}

#[test]
fn regression_akm2() {
    let input = "IFDEF PLY_CFG_UseEffect_PitchTable         ;CONFIG SPECIFIC
    ld de,PLY_AKM_PtPitches + PLY_AKM_Offset1b
    ldi
    ldi
        ELSE
        inc hl
        inc hl
        ENDIF";
    let (_ctx_, input) = ctx_and_span(input);

    let bin = dbg!(parse_conditional.parse(input.into()));
    assert!(bin.is_ok());
    dbg!(bin.unwrap().to_token());
}

#[test]
fn regression_akm3() {
    let input = "IFDEF PLY_CFG_UseEffects                           ;CONFIG SPECIFIC
        nop
    ELSE
        nop
    ENDIF";
    let (_ctx_, input) = ctx_and_span(input);

    let bin = dbg!(parse_conditional.parse(input.into()));
    assert!(bin.is_ok());
    dbg!(bin.unwrap().to_token());
}

#[test]
fn regression_akm4() {
    let input = "IFDEF PLY_CFG_UseEffects                           ;CONFIG SPECIFIC
        nop
    ELSE
dknr3:  ld de,4
    add hl,de
    ENDIF";
    let (_ctx_, input) = ctx_and_span(input);

    let bin = dbg!(parse_conditional.parse(input.into()));
    assert!(bin.is_ok());
    dbg!(bin.unwrap().to_token());
}

#[test]
fn regression_akm5() {
    let input = "IFDEF PLY_CFG_UseEffects                           ;CONFIG SPECIFIC
        IFDEF PLY_CFG_UseEffect_ArpeggioTable      ;CONFIG SPECIFIC
    ld de,PLY_AKM_PtArpeggios + PLY_AKM_Offset1b
    ldi
    ldi
            ELSE
            inc hl
            inc hl
            ENDIF ;PLY_CFG_UseEffect_ArpeggioTable
            IFDEF PLY_CFG_UseEffect_PitchTable         ;CONFIG SPECIFIC
    ld de,PLY_AKM_PtPitches + PLY_AKM_Offset1b
    ldi
    ldi
        ELSE
        inc hl
        inc hl
        ENDIF ;PLY_CFG_UseEffect_PitchTable
    ELSE
dknr3:  ld de,4
    add hl,de
    ENDIF";
    let (_ctx_, input) = ctx_and_span(input);
    let bin = dbg!(parse_conditional.parse(input.into()));
    assert!(bin.is_ok());
    dbg!(bin.unwrap().to_token());
}

#[test]
fn regression_crunched_section_sokoban() {
    let code = "


ENTITY_EMPTY = 1

ENTITY_FLOOR = 0
ENTITY_DESTINATION = 2
DEST_BIT = 1
ENTITY_BLOC = 4 ; ALWAYS in addition of floor or destination
BLOC_BIT = 2

ENTITY_VOID = 3

ENTITY_WALL = 8
WALL_BIT = 3
ENTITY_PLAYER = 16



	macro MAP_CHECK_BLOC bloc
		assert {bloc} == ENTITY_EMPTY || {bloc} == ENTITY_BLOC || {bloc} == ENTITY_DESTINATION || {bloc} == ENTITY_FLOOR || {bloc} == ENTITY_WALL || {bloc} == ENTITY_PLAYER || {bloc} == BD || {bloc} == ENTITY_VOID
	mend
	
	;;
	; Safely produce the data for a line of the map
	macro MAP_LINE9 a, b, c, d, e, f, g, h, i
		MAP_CHECK_BLOC {a}
		MAP_CHECK_BLOC {b}
		MAP_CHECK_BLOC {c}
		MAP_CHECK_BLOC {d}
		MAP_CHECK_BLOC {e}
		MAP_CHECK_BLOC {f}
		MAP_CHECK_BLOC {g}
		MAP_CHECK_BLOC {h}
		MAP_CHECK_BLOC {i}

		db E_
		db E_

		db {a}
		db {b}
		db {c}
		db {d}
		db {e}
		db {f}
		db {g}
		db {h}
		db {i}


		db E_
	mend

	macro MAP_LINE12 a, b, c, d, e, f, g, h, i,j,k,l
		MAP_CHECK_BLOC {a}
		MAP_CHECK_BLOC {b}
		MAP_CHECK_BLOC {c}
		MAP_CHECK_BLOC {d}
		MAP_CHECK_BLOC {e}
		MAP_CHECK_BLOC {f}
		MAP_CHECK_BLOC {g}
		MAP_CHECK_BLOC {h}
		MAP_CHECK_BLOC {i}

		db {a}
		db {b}
		db {c}
		db {d}
		db {e}
		db {f}
		db {g}
		db {h}
		db {i}

		db {j}
		db {k}
		db {l}
	mend

W_ = ENTITY_WALL
F_ = ENTITY_FLOOR
B_ = ENTITY_BLOC
D_ = ENTITY_DESTINATION
E_ = ENTITY_EMPTY
P_ = ENTITY_PLAYER


V_ = ENTITY_VOID

BD = B_ + D_

	macro MAP_EMPTY_LINE
		MAP_LINE9 E_,E_,E_,E_,E_,E_,E_,E_,E_
	mend

    LZAPU
.player_y db 5
.player_x db 6
        MAP_LINE12 E_,E_,E_,E_,W_,W_,W_,W_,W_,E_,E_,E_
        MAP_LINE12 E_,E_,W_,W_,W_,F_,F_,F_,W_,E_,E_,E_
        MAP_LINE12 E_,E_,W_,F_,F_,BD,W_,F_,W_,W_,E_,E_
        MAP_LINE12 E_,E_,W_,F_,W_,F_,F_,BD,F_,W_,E_,E_
        MAP_LINE12 E_,E_,W_,F_,BD,F_,F_,W_,F_,W_,E_,E_
        MAP_LINE12 E_,E_,W_,W_,F_,W_,D_,F_,F_,W_,E_,E_
        MAP_LINE12 E_,E_,E_,W_,F_,F_,F_,B_,W_,W_,E_,E_
        MAP_LINE12 E_,E_,E_,W_,W_,W_,F_,F_,W_,E_,E_,E_
        MAP_LINE12 E_,E_,E_,E_,E_,W_,W_,W_,W_,E_,E_,E_
        LZCLOSE
";

    let bin = dbg!(parse_z80_str(code));
    assert!(bin.is_ok());
}

#[test]
fn regression_label_parsing() {
    assert!(dbg!(parse_z80_str("ds_m4_rom_byte_storage equ $")).is_ok());

    let (_ctx_, input) = ctx_and_span("ds_m4_rom_byte_storage equ $");

    assert!(dbg!(inner_code_with_state(ParsingState::Standard, false).parse(input.into())).is_ok());

    let (_ctx_, input) = ctx_and_span(
        "ds_m4_rom_byte_storage equ $
    "
    );

    assert!(dbg!(inner_code_with_state(ParsingState::Standard, false).parse(input.into())).is_ok());

    let (_ctx_, input) = ctx_and_span(
        "ifndef ds_m4_rom_byte_storage
    ds_m4_rom_byte_storage equ $
        assert ds_m4_rom_byte_storage < 0x0010
        endif
        "
    );
    assert!(dbg!(inner_code_with_state(ParsingState::Standard, false).parse(input.into())).is_ok());

    let (_ctx_, input) = ctx_and_span(
        "    if USE_CPCWIFI

    ifndef ds_m4_rom_byte_storage
ds_m4_rom_byte_storage equ $
    assert ds_m4_rom_byte_storage < 0x0010
    endif

    assert ds_m4_rom_byte_storage == 0xe, \"Check if it is not hardcoded in memory\"
    endif
    "
    );
    assert!(dbg!(inner_code_with_state(ParsingState::Standard, false).parse(input.into())).is_ok());
}

#[test]
fn test_nested_array_assignment() {
    let code = r#"
        GRAY_CODE_ACTION_SET = 1
        GRAY_CODE_ACTION_RESET = 0
        
        GRAY_CODE_ACTION_ORDER = [ 
            [GRAY_CODE_ACTION_SET, 0+11],
            [GRAY_CODE_ACTION_SET, 1+11],
            [GRAY_CODE_ACTION_RESET, 0+11],
            [GRAY_CODE_ACTION_SET, 2+11],
            [GRAY_CODE_ACTION_SET, 0+11],
            [GRAY_CODE_ACTION_RESET, 1+11],
            [GRAY_CODE_ACTION_RESET, 0+11],
            [GRAY_CODE_ACTION_RESET, 2+11]
        ]
    "#;

    let result = parse_z80_str(code);
    assert!(
        result.is_ok(),
        "Nested array assignment should parse correctly: {:?}",
        result
    );

    let listing = result.unwrap();
    assert!(
        listing.len() >= 3,
        "Should parse at least 3 statements (2 constants + 1 array assignment)"
    );
}

#[test]
fn test_conditional_with_nested_array() {
    let code = r#"
VUMETER_HORIZONTAL equ 1
VUMETER_VERTICAL equ 2

VUMETER_KIND equ VUMETER_HORIZONTAL

	if VUMETER_KIND == VUMETER_HORIZONTAL

   ; Backward decompression -- get and put bytes backward
VUMETER1_START_ADDRESS equ 0xc800 + (80-15)/2 
VUMETER2_START_ADDRESS equ VUMETER1_START_ADDRESS + 0x1000
VUMETER3_START_ADDRESS equ VUMETER2_START_ADDRESS + 0x1000

VUMETER1_PENS = [6,8]
VUMETER2_PENS = [5,10]
VUMETER3_PENS = [13,14]

	else
VUMETER1_START_ADDRESS equ 0xc000
VUMETER2_START_ADDRESS equ VUMETER1_START_ADDRESS + 2
VUMETER3_START_ADDRESS equ VUMETER2_START_ADDRESS + 2

		GRAY_CODE_ACTION_SET equ 0
		GRAY_CODE_ACTION_RESET equ 1
		GRAY_CODE_ACTION_ORDER = [ 
			[GRAY_CODE_ACTION_SET, 0+11],
			[GRAY_CODE_ACTION_SET, 1+11],
			[GRAY_CODE_ACTION_RESET, 0+11],
			[GRAY_CODE_ACTION_SET, 2+11],
			[GRAY_CODE_ACTION_SET, 0+11],
			[GRAY_CODE_ACTION_RESET, 1+11],
			[GRAY_CODE_ACTION_RESET, 0+11],
			[GRAY_CODE_ACTION_RESET, 2+11]
		]

	endif
    "#;

    let result = parse_z80_str(code);
    assert!(
        result.is_ok(),
        "Conditional with nested array should parse correctly: {:?}",
        result
    );

    let listing = result.unwrap();
    // Should have parsed the horizontal branch with simple array assignments
    assert!(!listing.is_empty(), "Should parse at least some statements");
}

#[test]
fn test_complete_vumeter_file() {
    // Test complete vumeter code with complex features:
    // - Multiple nested IF/ELSE blocks
    // - Nested arrays with expressions
    // - Multiple nested repeat macros with iterators
    // - list_get function calls within conditionals
    // - Complex arithmetic in nested arrays
    // - Variable interpolation {{channel}}, {{flipping}}, etc.
    let code = r#"
VUMETER_HORIZONTAL equ 1
VUMETER_VERTICAL equ 2

VUMETER_KIND equ VUMETER_HORIZONTAL

	if VUMETER_KIND == VUMETER_HORIZONTAL

VUMETER1_START_ADDRESS equ 0xc800 + (80-15)/2 
VUMETER2_START_ADDRESS equ VUMETER1_START_ADDRESS + 0x1000
VUMETER3_START_ADDRESS equ VUMETER2_START_ADDRESS + 0x1000

VUMETER1_PENS = [6,8]
VUMETER2_PENS = [5,10]
VUMETER3_PENS = [13,14]

	else
VUMETER1_START_ADDRESS equ 0xc000
VUMETER2_START_ADDRESS equ VUMETER1_START_ADDRESS + 2
VUMETER3_START_ADDRESS equ VUMETER2_START_ADDRESS + 2

		GRAY_CODE_ACTION_SET equ 0
		GRAY_CODE_ACTION_RESET equ 1
		GRAY_CODE_ACTION_ORDER = [ 
			[GRAY_CODE_ACTION_SET, 0+11],
			[GRAY_CODE_ACTION_SET, 1+11],
			[GRAY_CODE_ACTION_RESET, 0+11],
			[GRAY_CODE_ACTION_SET, 2+11],
			[GRAY_CODE_ACTION_SET, 0+11],
			[GRAY_CODE_ACTION_RESET, 1+11],
			[GRAY_CODE_ACTION_RESET, 0+11],
			[GRAY_CODE_ACTION_RESET, 2+11]
		]

	endif


animate_vumeter
	ret
	ld bc, 0x7fc7 
	out (c),c

	ld a, 0
	inc a 
	and 1 
	jr z, .vol1_2

	repeat 2, flipping

.vol1_{{flipping}}
	ld a, 11
	ld de, VUMETER1_START_ADDRESS 
	ld hl, .volume_table_1_{{flipping}}

.vol2_{{flipping}}
	ld de, VUMETER2_START_ADDRESS 
	ld hl, .volume_table_2_{{flipping}}

.vol3_{{flipping}}
	ld de, VUMETER3_START_ADDRESS 
	ld hl, .volume_table_3_{{flipping}}
	jr .end
	endrepeat

.end
	ld bc, 0x7fc0 
	out (c),c
	ret

	repeat 2, flipping
	repeat 3, channel

		if VUMETER_KIND == VUMETER_HORIZONTAL
			.channel_pens = VUMETER{{channel}}_PENS

			if {flipping} % 2 == 0
				.pen1 = list_get(.channel_pens, 0)
				.pen2 = list_get(.channel_pens, 1)
			else
				.pen1 = list_get(.channel_pens, 1)
				.pen2 = list_get(.channel_pens, 0)
			endif

			repeat 16, vol, 0
				.volume_{{channel}}_{{vol}}_{{flipping}}
					repeat 16, current_pixel, 0
						.expect_pixel_vumeter = {vol} > 15-{current_pixel}
						if {current_pixel} % 2 == 0
							.current_screen_byte = 0
							.right_pen = 1
							.left_pen = 0

							if .expect_pixel_vumeter
								.left_pen = .pen1
							endif
						else
							if .expect_pixel_vumeter
								.right_pen = .pen2
							endif

							db 0
						endif
					endr

					repeat 16, current_pixel, 0
						.expect_pixel_vumeter = {vol} > {current_pixel}
						if {current_pixel} % 2 == 0
							.current_screen_byte = 0
							.right_pen = 1
							.left_pen = 0

							if .expect_pixel_vumeter
								.left_pen = .pen1
							endif
						else
							if .expect_pixel_vumeter
								.right_pen = .pen2
							endif

							db 0
						endif
					endr
			endrepeat
		else
			repeat 16, vol , 0
			.current_screen_address = VUMETER{{channel}}_START_ADDRESS
			.current_delta = 0
			.volume_{{channel}}_{{vol}}

			repeat 15, pos, 0
				.current_screen_value = 0
					
				if false
					db 0b01010101
				else
					db .current_screen_value
				endif

				current_gray_code_action = list_get(GRAY_CODE_ACTION_ORDER, {pos}%8)

				if list_get(current_gray_code_action, 0) == GRAY_CODE_ACTION_SET
					.current_delta = .current_delta + (1 << (list_get(current_gray_code_action, 1)-11))
					.current_screen_address = .current_screen_address + (1 << (list_get(current_gray_code_action, 1)-11))
				else
					.current_delta = .current_delta & ~(1 << (list_get(current_gray_code_action, 1)-11))
					.current_screen_address = .current_screen_address & ~(1 << (list_get(current_gray_code_action, 1)-11))
				endif

				if {pos}%8 == 7
					.current_screen_address = .current_screen_address + 80
				endif
			endr

			endrepeat
		endif

	.volume_table_{{channel}}_{{flipping}}
			repeat 16, vol, 0
				dw .volume_{{channel}}_{{vol}}_{{flipping}}
			endrepeat

	endrepeat
	endrepeat

lectpsg    
	LD B,0xF4
	OUT (C),A
	LD BC,0xF6C0
	OUT (C),C
	xor a
	out (c),a
	LD BC,0xF792
	OUT (C),C
	LD BC,0xF640
	OUT (C),C
	LD B,0xF4
	IN A,(C)
	LD BC,0xF782
	OUT (C),C
	dec b
	ld c,0
	out (c),c
	RET
    "#;

    let res = parse_z80_str(code);
    assert!(
        res.is_ok(),
        "Failed to parse complete vumeter file (HORIZONTAL): {:?}",
        res.err()
    );

    let listing = res.unwrap();
    assert!(
        !listing.is_empty(),
        "Should parse at least some statements from complete vumeter file"
    );
}

#[test]
fn test_vumeter_vertical_with_gray_code_array() {
    // Test the ELSE branch with VUMETER_VERTICAL which contains the nested GRAY_CODE_ACTION_ORDER array
    // This is what's failing in the real code!
    let code = r#"
VUMETER_HORIZONTAL equ 1
VUMETER_VERTICAL equ 2

VUMETER_KIND equ VUMETER_VERTICAL

	if VUMETER_KIND == VUMETER_HORIZONTAL

VUMETER1_START_ADDRESS equ 0xc800 + (80-15)/2 
VUMETER1_PENS = [6,8]

	else

VUMETER1_START_ADDRESS equ 0xc000
VUMETER2_START_ADDRESS equ VUMETER1_START_ADDRESS + 2
VUMETER3_START_ADDRESS equ VUMETER2_START_ADDRESS + 2

		GRAY_CODE_ACTION_SET equ 0
		GRAY_CODE_ACTION_RESET equ 1
		GRAY_CODE_ACTION_ORDER = [ 
			[GRAY_CODE_ACTION_SET, 0+11],
			[GRAY_CODE_ACTION_SET, 1+11],
			[GRAY_CODE_ACTION_RESET, 0+11],
			[GRAY_CODE_ACTION_SET, 2+11],
			[GRAY_CODE_ACTION_SET, 0+11],
			[GRAY_CODE_ACTION_RESET, 1+11],
			[GRAY_CODE_ACTION_RESET, 0+11],
			[GRAY_CODE_ACTION_RESET, 2+11]
		]

	endif

test_label
	ld a, 1
	ret
    "#;

    let res = parse_z80_str(code);
    assert!(
        res.is_ok(),
        "Failed to parse VERTICAL mode with GRAY_CODE_ACTION_ORDER: {:?}",
        res.err()
    );

    let listing = res.unwrap();
    assert!(!listing.is_empty(), "Should parse VERTICAL mode statements");
}

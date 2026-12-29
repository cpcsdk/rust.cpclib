// Instructions module - contains instruction parsing functions and constants

use cpclib_common::winnow::ascii::{Caseless, alpha1};
use cpclib_common::winnow::combinator::{
    alt, cut_err, delimited, fail, not, opt, preceded, separated, terminated
};
use cpclib_common::winnow::error::{ErrMode, StrContext, StrContextValue};
use cpclib_common::winnow::stream::{Stream, UpdateSlice};
use cpclib_common::winnow::{ModalResult, Parser};
use cpclib_tokens::{DataAccessElem, ExprElement, FlagTest, Mnemonic};

// Import from common module
use super::common::{eq_ascii_nocase, fnv1a_ascii_upper};
// Import from expression module
use super::expression::{
    located_expr, parse_address, parse_expr, parse_hl_address, parse_indexregister_address,
    parse_reg_address
};
// Import from obtained module - types
use super::obtained::LocatedDataAccess;
// Import from registers module
use super::registers::{
    parse_indexregister_with_index, parse_indexregister8, parse_indexregister16, parse_register_de,
    parse_register_hl, parse_register_i, parse_register_r, parse_register_sp, parse_register8,
    parse_register16
};
use crate::error::WarningCategory;
use crate::{
    InnerZ80Span, LocatedExpr, LocatedToken, LocatedTokenInner, SourceString, Z80ParserError,
    hashed_choice, my_space0, my_space1, parse_comma, parse_flag_test_located, parse_register_a,
    parse_register_af, parse_register_bc, parse_register_c, parse_register_ix, parse_register_ixh,
    parse_register_ixl, parse_register_iy, parse_register_iyh, parse_register_iyl, parse_value,
    parse_word
};

include!(concat!(env!("OUT_DIR"), "/instructions_names_generated.rs"));

/// The warning message used for every "fake instruction" this parser
/// accepts as a convenience (assembled using several real opcodes rather
/// than corresponding to one genuine Z80 instruction) - a single shared
/// constant rather than a string repeated at each call site, so a token can
/// be asked directly whether it's specifically a fake instruction
/// (`LocatedToken::is_fake_instruction`, `obtained.rs`) instead of a caller
/// having to guess from the generic "did this token produce *any* warning"
/// signal.
pub const FAKE_INSTRUCTION_WARNING: &str =
    "This is a fake instruction assembled using several opcodes";

/// See `FAKE_INSTRUCTION_WARNING`'s own doc comment for why this is a
/// constant rather than a repeated string literal -
/// `LocatedToken::is_redundant_accumulator_prefix` checks against it
/// directly.
pub const REDUNDANT_ACCUMULATOR_WARNING: &str =
    "The explicit 'A,' accumulator prefix is not mandatory here";

/// Wrap `token` in whichever of the fake-instruction / redundant-explicit-
/// accumulator-prefix warnings applies, given the parsed optional `first`
/// slot (the register - if any - written before the comma) - the two are
/// mutually exclusive (a fake instruction's `first` is always `DE`/`HL`/an
/// index register, never plain `A`), so at most one ever fires. Shared by
/// every `ADD`/`ADC`/`SBC`/`CP`/`SUB`/`AND`/`OR`/`XOR` parser, all of which
/// share this exact optional-accumulator-prefix shape.
///
/// Checks `input`'s own `ParserOptions::disabled_warning_categories` before
/// constructing a `WarningWrapper` at all - disabling a warning class must
/// avoid *generating* it, not just filter it out downstream: several LSP
/// features key real behavior off `is_warning()`/`is_fake_instruction()`,
/// so a token that's still wrapped (even if nothing renders the warning
/// later) would be wrong, not just noisy. This never affects the real
/// fake-instruction *expansion* - that keys off the raw operand shape
/// (`arg1.is_register_de()`/`is_register_hl()`), entirely independent of
/// whether the token was ever wrapped.
fn wrap_optional_accumulator_warning(
    token: LocatedTokenInner,
    is_redundant_a: bool,
    is_fake: bool,
    input: &InnerZ80Span
) -> LocatedTokenInner {
    let disabled = input.state.options().disabled_warning_categories;
    if is_fake && !disabled.contains(WarningCategory::FakeInstruction) {
        LocatedTokenInner::WarningWrapper(Box::new(token), FAKE_INSTRUCTION_WARNING.into())
    }
    else if is_redundant_a && !disabled.contains(WarningCategory::RedundantAccumulatorPrefix) {
        LocatedTokenInner::WarningWrapper(Box::new(token), REDUNDANT_ACCUMULATOR_WARNING.into())
    }
    else {
        token
    }
}

/// Wrap `token` in the fake-instruction warning when one of its operands is
/// `(IX)` or `(IY)` written without its displacement: no instruction reads
/// the memory so but `JP (IX)`, which is parsed as another operand. It is
/// assembled as `(IX+0)`.
///
/// As for the other warnings, nothing is wrapped when their category is
/// disabled (see [`wrap_optional_accumulator_warning`]). The redundant `A,`
/// of `ADD A,(IX)` keeps its own warning, inside this one.
pub(super) fn wrap_missing_displacement_warning(
    token: LocatedTokenInner,
    input: &InnerZ80Span
) -> LocatedTokenInner {
    let is_missing = |arg: &Option<LocatedDataAccess>| {
        matches!(
            arg,
            Some(LocatedDataAccess::IndexRegister16WithIndex(_, _, _, span))
                if !span.as_str().contains(['+', '-'])
        )
    };
    let is_already_fake = matches!(
        &token,
        LocatedTokenInner::WarningWrapper(_, msg) if msg.as_ref() == FAKE_INSTRUCTION_WARNING
    );
    let is_fake = matches!(
        token.unwrapped(),
        LocatedTokenInner::OpCode(_, arg1, arg2, _) if is_missing(arg1) || is_missing(arg2)
    );

    if is_fake
        && !is_already_fake
        && !input
            .state
            .options()
            .disabled_warning_categories
            .contains(WarningCategory::FakeInstruction)
    {
        LocatedTokenInner::WarningWrapper(Box::new(token), FAKE_INSTRUCTION_WARNING.into())
    }
    else {
        token
    }
}

/// Parse any opcode having no argument
pub fn parse_opcode_no_arg(input: &mut InnerZ80Span) -> ModalResult<LocatedToken, Z80ParserError> {
    let cloned = *input;
    let input_start = input.checkpoint();

    let token: LocatedToken = preceded(
        my_space0,
        alpha1.verify_map(|word: &[u8]| {
            match fnv1a_ascii_upper(word) {
                h if hashed_choice!(h, word, b"CCF") => Some(Mnemonic::Ccf),
                h if hashed_choice!(h, word, b"CPD") => Some(Mnemonic::Cpd),
                h if hashed_choice!(h, word, b"CPDR") => Some(Mnemonic::Cpdr),
                h if hashed_choice!(h, word, b"CPI") => Some(Mnemonic::Cpi),
                h if hashed_choice!(h, word, b"CPIR") => Some(Mnemonic::Cpir),
                h if hashed_choice!(h, word, b"CPL") => Some(Mnemonic::Cpl),
                h if hashed_choice!(h, word, b"DAA") => Some(Mnemonic::Daa),
                h if hashed_choice!(h, word, b"DI") => Some(Mnemonic::Di),
                h if hashed_choice!(h, word, b"EI") => Some(Mnemonic::Ei),
                h if hashed_choice!(h, word, b"EXX") => Some(Mnemonic::Exx),
                h if hashed_choice!(h, word, b"HALT") => Some(Mnemonic::Halt),
                h if hashed_choice!(h, word, b"IND") => Some(Mnemonic::Ind),
                h if hashed_choice!(h, word, b"INDR") => Some(Mnemonic::Indr),
                h if hashed_choice!(h, word, b"INI") => Some(Mnemonic::Ini),
                h if hashed_choice!(h, word, b"INIR") => Some(Mnemonic::Inir),
                h if hashed_choice!(h, word, b"LDD") => Some(Mnemonic::Ldd),
                h if hashed_choice!(h, word, b"LDDR") => Some(Mnemonic::Lddr),
                h if hashed_choice!(h, word, b"LDI") => Some(Mnemonic::Ldi),
                h if hashed_choice!(h, word, b"LDIR") => Some(Mnemonic::Ldir),
                h if hashed_choice!(h, word, b"NEG") => Some(Mnemonic::Neg),
                h if hashed_choice!(h, word, b"NOPS2") => Some(Mnemonic::Nop2),
                h if hashed_choice!(h, word, b"OTDR") => Some(Mnemonic::Otdr),
                h if hashed_choice!(h, word, b"OTIR") => Some(Mnemonic::Otir),
                h if hashed_choice!(h, word, b"OUTD") => Some(Mnemonic::Outd),
                h if hashed_choice!(h, word, b"OUTDR") => Some(Mnemonic::Otdr),
                h if hashed_choice!(h, word, b"OUTI") => Some(Mnemonic::Outi),
                h if hashed_choice!(h, word, b"OUTIR") => Some(Mnemonic::Otir),
                h if hashed_choice!(h, word, b"RETI") => Some(Mnemonic::Reti),
                h if hashed_choice!(h, word, b"RETN") => Some(Mnemonic::Retn),
                h if hashed_choice!(h, word, b"RLA") => Some(Mnemonic::Rla),
                h if hashed_choice!(h, word, b"RLCA") => Some(Mnemonic::Rlca),
                h if hashed_choice!(h, word, b"RLD") => Some(Mnemonic::Rld),
                h if hashed_choice!(h, word, b"RRA") => Some(Mnemonic::Rra),
                h if hashed_choice!(h, word, b"RRCA") => Some(Mnemonic::Rrca),
                h if hashed_choice!(h, word, b"RRD") => Some(Mnemonic::Rrd),
                h if hashed_choice!(h, word, b"SCF") => Some(Mnemonic::Scf),
                _ => None
            }
        })
    )
    .with_taken()
    .map(|(mne, span)| {
        let span = cloned.update_slice(span);
        LocatedTokenInner::OpCode(mne, None, None, None).into_located_token_at(span)
    })
    .parse_next(input)?;

    // http://rasm.wikidot.com/directives:repete
    // Some instructions may have repeated counts, so we modify them
    let token: LocatedToken = match &token.inner.as_ref().left().unwrap() {
        LocatedTokenInner::OpCode(
            Mnemonic::Ldi
            | Mnemonic::Ldd
            | Mnemonic::Rlca
            | Mnemonic::Rrca
            | Mnemonic::Ini
            | Mnemonic::Ind
            | Mnemonic::Outi
            | Mnemonic::Outd
            | Mnemonic::Halt,
            located_data_access,
            located_data_access1,
            register8
        ) => {
            debug_assert!(located_data_access.is_none());
            debug_assert!(located_data_access1.is_none());
            debug_assert!(register8.is_none());

            let repeat = opt(preceded(my_space1, located_expr)).parse_next(input)?;
            if let Some(repeat) = repeat {
                LocatedTokenInner::RepeatToken {
                    token: Box::new(token),
                    repeat
                }
                .into_located_token_between(&input_start, *input)
            }
            else {
                token
            }
        },

        _ => token
    };

    Ok(token)
}

// ============================================================================
// INSTRUCTION PARSING FUNCTIONS (moved from parser.rs)
// ============================================================================

/// Parse ex af, af' instruction
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_ex_af(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    (
        //        parse_word(b"EX"),
        parse_register_af,
        parse_comma,
        parse_word(b"AF'")
    )
        .map(|_| LocatedTokenInner::new_opcode(Mnemonic::ExAf, None, None))
        .parse_next(input)
}

/// Parse ex hl, de instruction
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_ex_hl_de(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    alt((
        (
            //          Caseless("EX"),
            //          space1,
            parse_register_hl,
            parse_comma,
            parse_register_de
        )
            .value(()),
        (
            //            Caseless("EX"),
            //        space1,
            parse_register_de,
            parse_comma,
            parse_register_hl
        )
            .value(())
    ))
    .map(|_| LocatedTokenInner::new_opcode(Mnemonic::ExHlDe, None, None))
    .parse_next(input)
}

/// Parse ex (sp), hl
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_ex_mem_sp(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let destination = (
        //     Caseless("EX"),
        //      space1,
        ('('),
        my_space0,
        parse_register_sp,
        my_space0,
        (')'),
        parse_comma,
        alt((parse_register_hl, parse_indexregister16))
    )
        .parse_next(input)?;

    Ok(LocatedTokenInner::new_opcode(
        Mnemonic::ExMemSp,
        Some(destination.6),
        None
    ))
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_ld(
    mnemonic_name_parsed: bool
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    #[cfg_attr(target_arch = "wasm32", inline(never))]
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        alt((
            parse_ld_fake(mnemonic_name_parsed),
            parse_ld_normal(mnemonic_name_parsed)
        ))
        .parse_next(input)
    }
}

/// Parse artifical LD instruction (would be replaced by several real instructions)
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_ld_fake(
    mnemonic_name_parsed: bool
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    #[cfg_attr(target_arch = "wasm32", inline(never))]
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        if !mnemonic_name_parsed {
            terminated(parse_word(b"LD"), my_space1).parse_next(input)?;
        }

        let dst = alt((
            terminated(
                alt((parse_register16, parse_indexregister16)),
                not(alt((Caseless(".low"), Caseless(".high"))))
            ),
            parse_hl_address,
            parse_indexregister_with_index
        ))
        .parse_next(input)?;

        let _ = parse_comma(input)?;

        // TODO - add https://z00m128.github.io/sjasmplus/documentation.html#s_fake_instructions

        let src = if dst.is_register_hl() {
            opt(parse_register_sp).parse_next(input)?
        }
        else {
            None
        };

        let src = if let Some(src) = src {
            src
        }
        else if dst.is_register16() {
            alt((
                terminated(
                    alt((parse_register16, parse_indexregister16)),
                    not(alt((Caseless(".low"), Caseless(".high"))))
                ),
                parse_hl_address,
                parse_indexregister_with_index
            ))
            .parse_next(input)?
        }
        else
        // mem-like
        {
            terminated(
                parse_register16,
                not(alt((Caseless(".low"), Caseless(".high"))))
            )
            .parse_next(input)?
        };

        let token = LocatedTokenInner::new_opcode(Mnemonic::Ld, Some(dst), Some(src));

        let warning =
            LocatedTokenInner::WarningWrapper(Box::new(token), FAKE_INSTRUCTION_WARNING.into());

        Ok(warning)
    }
}

/// Parse the valids LD versions
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_ld_normal(
    mnemonic_name_parsed: bool
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        if !mnemonic_name_parsed {
            parse_word(b"LD").parse_next(input)?;
        }

        let _start = *input;
        let dst = cut_err(
            alt((
                alt((
                    parse_reg_address,
                    parse_indexregister_with_index,
                    parse_register_sp,
                    terminated(
                        parse_register16,
                        not(alt((Caseless(".low"), Caseless(".high"))))
                    ),
                    parse_register8,
                    parse_indexregister16,
                    parse_indexregister8,
                    parse_register_i
                )),
                alt((parse_register_r, parse_hl_address, parse_address))
            ))
            .context(StrContext::Label("LD: wrong destination"))
        )
        .parse_next(input)?;

        let _ = cut_err(parse_comma.context(StrContext::Label("LD: missing comma")))
            .parse_next(input)?;

        // src possibilities depend on dst
        let src = cut_err(cut_err(parse_ld_normal_src(&dst)))
            .context(StrContext::Label("LD: wrong source"))
            .parse_next(input)?;

        let token = LocatedTokenInner::new_opcode(Mnemonic::Ld, Some(dst), Some(src));

        Ok(token)
    }
}

/// Parse the source of LD depending on its destination
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn parse_ld_normal_src(
    dst: &LocatedDataAccess
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedDataAccess, Z80ParserError> + '_ {
    move |input: &mut InnerZ80Span| {
        let input_start = input.checkpoint();
        if dst.is_register_sp() {
            alt((
                parse_register_hl,
                parse_indexregister16,
                parse_address,
                parse_expr
            ))
            .parse_next(input)
        }
        else if dst.is_address_in_register16() {
            // by construction it is HL
            alt((parse_register8, parse_expr)).parse_next(input)
        }
        else if dst.is_register16() | dst.is_indexregister16() {
            alt((parse_address, parse_expr)).parse_next(input)
        }
        else if dst.is_register8() {
            // todo find a way to merge them together
            if dst.is_register_a() {
                alt((
                    parse_indexregister_with_index,
                    parse_reg_address,
                    parse_address,
                    parse_register8,
                    parse_indexregister8,
                    parse_register_i,
                    parse_register_r,
                    parse_expr
                ))
                .parse_next(input)
            }
            else {
                alt((
                    parse_indexregister_with_index,
                    parse_hl_address,
                    parse_address,
                    parse_register8,
                    parse_indexregister8.verify(|src| {
                        !((dst.is_register_h() || dst.is_register_l())
                            && (src.is_register_ixl()
                                || src.is_register_ixh()
                                || src.is_register_ixl()
                                || src.is_register_ixh()))
                    }),
                    parse_expr
                ))
                .parse_next(input)
            }
        }
        else if dst.is_indexregister8() {
            alt((
                parse_indexregister_with_index,
                parse_hl_address,
                parse_address,
                parse_register8,
                (alt((parse_register_ixh, parse_register_ixl))
                    .verify(|_| dst.is_register_ixl() || dst.is_register_ixh())),
                (alt((parse_register_iyh, parse_register_iyl))
                    .verify(|_| dst.is_register_iyl() || dst.is_register_iyh())),
                parse_expr
            ))
            .parse_next(input)
        }
        else if dst.is_memory() {
            alt((
                parse_register16,
                parse_register8,
                parse_register_sp,
                parse_indexregister16
            ))
            .parse_next(input)
        }
        else if dst.is_address_in_register16() {
            parse_register8(input)
        }
        else if dst.is_indexregister_with_index() {
            alt((parse_register8, parse_expr)).parse_next(input)
        }
        else if dst.is_register_i() || dst.is_register_r() {
            parse_register_a(input)
        }
        else {
            input.reset(&input_start);
            Err(ErrMode::Backtrack(Z80ParserError::from_input(input)))
        }
    }
}

/// Parse RES, SET and BIT instructions
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_res_set_bit(
    res_or_set: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let bit = cut_err(parse_expr.context(StrContext::Label("Wrong bit definition")))
            .parse_next(input)?;

        let _ = cut_err(parse_comma).parse_next(input)?;

        let operand = cut_err(
            alt((
                parse_register8,
                parse_hl_address,
                parse_indexregister_with_index
            ))
            .context(StrContext::Label("Wrong destination"))
        )
        .parse_next(input)?;

        // RES and SET on (IX+d) / (IY+d) can also copy the result in a register.
        // BIT copies nothing (http://www.z80.info/z80undoc.htm), but its opcode
        // has the same eight encodings (DD CB d 40..7F): the register selects
        // which one is assembled, so that a disassembled program assembles
        // back into the same bytes. Without it, the documented one is made.
        let hidden_arg = if operand.is_indexregister_with_index() {
            opt(preceded(parse_comma, parse_register8)).parse_next(input)?
        }
        else {
            None
        };

        Ok(LocatedTokenInner::OpCode(
            res_or_set,
            Some(bit),
            Some(operand),
            hidden_arg.map(|d| d.get_register8().unwrap())
        ))
    }
}

/// Parse CP tokens. Consistent with `parse_add_or_adc`'s shape: `arg1` is
/// the optional explicit `A,` prefix (`Some` when written, `None` when
/// implicit - `CP A,r` and `CP r` are the same instruction), `arg2` is the
/// mandatory compared value. Unlike `ADD`/`ADC`, `CP` has no non-accumulator
/// form at all, so there's no branching on `arg1`'s own kind here.
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_cp(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let first = opt(terminated(parse_register_a, parse_comma)).parse_next(input)?;

    let second = cut_err(
        alt((
            parse_register8,
            parse_indexregister8,
            parse_hl_address,
            parse_indexregister_with_index,
            parse_expr
        ))
        .context(StrContext::Label("CP: wrong argument"))
    )
    .parse_next(input)?;

    let is_redundant_a = first.as_ref().is_some_and(|f| f.is_register_a());
    let token = LocatedTokenInner::new_opcode(Mnemonic::Cp, first, Some(second));
    Ok(wrap_optional_accumulator_warning(
        token,
        is_redundant_a,
        false,
        &*input
    ))
}

/// ...
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_djnz(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    preceded(opt(parse_comma), parse_expr)
        .map(|expr| LocatedTokenInner::new_opcode(Mnemonic::Djnz, Some(expr), None))
        .parse_next(input)
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
/// Parses `AND`/`OR`/`XOR`. Consistent with `parse_add_or_adc`/`parse_cp`'s
/// shape: `arg1` is the optional explicit `A,` prefix (`Some` when written,
/// `None` when implicit - `AND A,r` and `AND r` are the same instruction),
/// `arg2` is the mandatory real operand. None of these three has a
/// non-accumulator (16-bit) form at all, so there's no branching on `arg1`'s
/// own kind, unlike `SUB`/`ADD`/`ADC`.
pub fn parse_logical_operator(
    operator: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let first = opt(terminated(parse_register_a, parse_comma)).parse_next(input)?;

        let second = alt((
            parse_register8,
            parse_indexregister8,
            parse_hl_address,
            parse_indexregister_with_index,
            parse_expr
        ))
        .context(StrContext::Label("Wrong logical operand"))
        .parse_next(input)?;

        let is_redundant_a = first.as_ref().is_some_and(|f| f.is_register_a());
        let token = LocatedTokenInner::new_opcode(operator, first, Some(second));
        Ok(wrap_optional_accumulator_warning(
            token,
            is_redundant_a,
            false,
            &*input
        ))
    }
}

/// Substraction with A register. Consistent with `parse_add_or_adc`'s shape:
/// `arg1` is the optional explicit register prefix - `A` (or implicit, for
/// the real 8-bit `SUB`), or `DE`/`HL` (for the fake 16-bit `SUB DE,rr`/
/// `SUB HL,rr` shorthand, same as before) - `arg2` is always the mandatory
/// real second operand. Previously the normal 8-bit case silently discarded
/// an explicit `A,` prefix entirely (`let _a_opt = ...`), putting the
/// compared value in `arg1` with `arg2` always `None` - inconsistent with
/// the fake 16-bit case, which already used both slots.
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_sub(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let first = opt(terminated(
        alt((parse_register_a, parse_register_de, parse_register_hl)),
        parse_comma
    ))
    .parse_next(input)?;

    let is_fake = first
        .as_ref()
        .map(|f| f.is_register_de() || f.is_register_hl())
        .unwrap_or(false);

    let second = if is_fake {
        // Fake instruction: sub de,rr or sub hl,rr
        alt((parse_register16, parse_register_sp)).parse_next(input)?
    }
    else {
        // Normal SUB: sub A,operand or sub operand (A implicit or explicit)
        alt((
            parse_register8,
            parse_indexregister8,
            parse_hl_address,
            parse_indexregister_with_index,
            parse_expr
        ))
        .parse_next(input)?
    };

    let is_redundant_a = !is_fake && first.as_ref().is_some_and(|f| f.is_register_a());
    let token = LocatedTokenInner::new_opcode(Mnemonic::Sub, first, Some(second));
    Ok(wrap_optional_accumulator_warning(
        token,
        is_redundant_a,
        is_fake,
        &*input
    ))
}

/// Par se the SBC instruction
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_sbc(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    //  let _ =Caseless("SBC").parse_next(input)?;
    //   let _ =space1(input)?;

    let opera = opt(terminated(
        alt((parse_register_a, parse_register_hl, parse_register_de)),
        parse_comma
    ))
    .parse_next(input)?;

    let operb = if opera.as_ref().map(|r| r.is_register_a()).unwrap_or(true) {
        alt((
            parse_register8,
            parse_indexregister8,
            parse_hl_address,
            parse_indexregister_with_index,
            parse_expr
        ))
        .parse_next(input)
    }
    else {
        alt((parse_register16, parse_register_sp)).parse_next(input)
    }?;

    // Check if this is a fake instruction (sbc de,rr)
    let is_fake =
        opera.as_ref().map(|o| o.is_register_de()).unwrap_or(false) && operb.is_register16();
    let is_redundant_a = !is_fake && opera.as_ref().is_some_and(|o| o.is_register_a());

    let token = LocatedTokenInner::new_opcode(Mnemonic::Sbc, opera, Some(operb));
    Ok(wrap_optional_accumulator_warning(
        token,
        is_redundant_a,
        is_fake,
        &*input
    ))
}

/// Parse ADC and ADD instructions
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_add_or_adc(
    add_or_adc: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let first = opt(terminated(
            alt((
                parse_register_a,
                parse_register_hl,
                parse_indexregister16,
                parse_register_de
            )),
            parse_comma
        ))
        .parse_next(input)?;

        let second = if first.as_ref().map(|f| f.is_register8()).unwrap_or(true) {
            alt((
                parse_register8,
                parse_indexregister8,
                parse_hl_address,
                parse_indexregister_with_index,
                parse_expr
            ))
            .parse_next(input)
        }
        else if first.as_ref().unwrap().is_register16() {
            alt((parse_register16, parse_register_sp)).parse_next(input) // Case for HL XXX AF is accepted whereas it is not the case in real life
        }
        else if first.as_ref().unwrap().is_indexregister16() {
            alt((
                parse_register_bc,
                parse_register_de,
                parse_register_hl,
                parse_register_sp,
                parse_register_ix.verify(|_| first.as_ref().unwrap().is_register_ix()),
                parse_register_iy.verify(|_| first.as_ref().unwrap().is_register_iy())
            ))
            .parse_next(input)
        }
        else {
            return Err(ErrMode::Cut(Z80ParserError::from_input(input)));
        }?;

        // Check if this is a fake instruction (adc de,rr or add de,rr)
        let is_fake =
            first.as_ref().map(|f| f.is_register_de()).unwrap_or(false) && second.is_register16();
        let is_redundant_a = !is_fake && first.as_ref().is_some_and(|f| f.is_register_a());

        let token = LocatedTokenInner::new_opcode(add_or_adc, first, Some(second));
        Ok(wrap_optional_accumulator_warning(
            token,
            is_redundant_a,
            is_fake,
            &*input
        ))
    }
}

/// ...
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_push_n_pop(
    push_or_pop: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let mut registers: Vec<_> = separated(
            1..,
            alt((parse_register16, parse_indexregister16)),
            parse_comma
        )
        .context(StrContext::Label(
            "expected register pair: BC, DE, HL, AF, IX or IY"
        ))
        .parse_next(input)?;

        if registers.len() > 1 {
            match push_or_pop {
                Mnemonic::Push => Ok(LocatedTokenInner::MultiPush(registers)),
                Mnemonic::Pop => Ok(LocatedTokenInner::MultiPop(registers)),
                _ => unreachable!()
            }
        }
        else {
            let register = registers.remove(0);
            Ok(LocatedTokenInner::new_opcode(
                push_or_pop,
                Some(register),
                None
            ))
        }
    }
}

/// ...
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_ret(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let cond = opt(parse_flag_test_located).parse_next(input)?;

    let token = LocatedTokenInner::new_opcode(
        Mnemonic::Ret,
        cond.map(|(cond, span)| LocatedDataAccess::FlagTest(cond, span.into())),
        None
    );

    Ok(token)
}

/// ...
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_inc_dec(
    inc_or_dec: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let register = alt((
            parse_register16,
            parse_indexregister16,
            parse_register8,
            parse_indexregister8,
            parse_register_sp,
            parse_hl_address,
            parse_indexregister_with_index
        ))
        .parse_next(input)?;

        Ok(LocatedTokenInner::new_opcode(
            inc_or_dec,
            Some(register),
            None
        ))
    }
}

/// TODO manage other out formats
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_out(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    //  let _ =parse_word(b"OUT").parse_next(input)?;

    // get the port proposal
    let port = alt((parse_portc, parse_portnn)).parse_next(input)?;

    // the vlaue depends on the port
    let cloned = *input;
    let (value, span) = if port.is_port_c() {
        // reg c
        opt(preceded(
            parse_comma,
            alt((
                parse_register8,
                alt((
                    parse_word(b"f").take(),
                    parse_value
                        .verify(|e| e.is_value() && e.value() == 0)
                        .take()
                ))
                .map(|w| {
                    LocatedDataAccess::Expression(LocatedExpr::Value(
                        0,
                        cloned.update_slice(w).into()
                    ))
                })
            ))
        ))
        .with_taken()
        .parse_next(input)?
    }
    else {
        preceded(parse_comma, parse_register_a)
            .map(Some)
            .with_taken()
            .parse_next(input)?
    };

    let cloned = *input;
    let value = value.unwrap_or(LocatedDataAccess::Expression(LocatedExpr::Value(0, {
        cloned.update_slice(span).into()
    })));

    Ok(LocatedTokenInner::new_opcode(
        Mnemonic::Out,
        Some(port),
        Some(value)
    ))
}

/// Parse all the in flavors
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_in(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    // let _ =parse_word(b"IN").parse_next(input)?;
    let cloned = *input;
    // get the port proposal
    let (destination, span) = opt(terminated(
        alt((
            parse_register8,
            alt((Caseless("f").take(), "0")).map(|span| {
                LocatedDataAccess::Expression(LocatedExpr::Value(
                    0,
                    cloned.update_slice(span).into()
                ))
            })
        )),
        parse_comma
    ))
    .with_taken()
    .parse_next(input)?;

    let cloned = *input;
    let destination = destination.unwrap_or(LocatedDataAccess::Expression(LocatedExpr::Value(
        0,
        cloned.update_slice(span).into()
    )));

    let port = cut_err(alt((
        parse_portc,
        parse_portnn.verify(|_| {
            destination
                .get_register8()
                .map(|r| r.is_a())
                .unwrap_or(false)
        })
    )))
    .parse_next(input)?;

    Ok(LocatedTokenInner::new_opcode(
        Mnemonic::In,
        Some(destination),
        Some(port)
    ))
}

/// Parse the rst instruction
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_rst(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    // let _ =parse_word(b"RST").parse_next(input)?;
    let val = parse_expr(input)?;

    Ok(LocatedTokenInner::new_opcode(
        Mnemonic::Rst,
        Some(val),
        None
    ))
}

#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_rst_fake(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let (flag, _, val) = (
        parse_flag_test_located.verify(|(t, _)| {
            t == &FlagTest::Z || t == &FlagTest::NZ || t == &FlagTest::C || t == &FlagTest::NC
        }),
        parse_comma,
        parse_expr
    )
        .parse_next(input)?;

    let flag = LocatedDataAccess::FlagTest(flag.0, flag.1.into());

    let token = LocatedTokenInner::new_opcode(Mnemonic::Rst, Some(flag), Some(val));
    let warning =
        LocatedTokenInner::WarningWrapper(Box::new(token), FAKE_INSTRUCTION_WARNING.into());

    Ok(warning)
}

/// Parse the IM instruction
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_im(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    // let _ =parse_word(b"IM").parse_next(input)?;
    let val = parse_expr(input)?;

    Ok(LocatedTokenInner::new_opcode(Mnemonic::Im, Some(val), None))
}

/// Parse all RLC, RL, RR, SLA, SRA flavors
/// RLC A
/// RLC B
/// RLC C
/// RLC D
/// RLC E
/// RLC H
/// RLC L
/// RLC (HL)
/// RLC (IX+n)
/// RLC (IY+n)
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_shifts_and_rotations(
    oper: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    #[cfg_attr(target_arch = "wasm32", inline(never))]
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let _start = *input;
        let arg = alt((
            parse_register8,
            parse_hl_address,
            parse_indexregister_with_index
        ))
        .parse_next(input)?;

        // hidden opcodes
        let arg2 = opt(preceded(parse_comma, parse_register8)).parse_next(input)?;

        Ok(LocatedTokenInner::new_opcode(oper, Some(arg), arg2))
    }
}

pub fn parse_shifts_and_rotations_fake(
    oper: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let _start = *input;
        let arg = alt((parse_register16,)).parse_next(input)?;

        let token = LocatedTokenInner::new_opcode(oper, Some(arg), None);
        let warning =
            LocatedTokenInner::WarningWrapper(Box::new(token), FAKE_INSTRUCTION_WARNING.into());

        Ok(warning)
    }
}

/// Parse SRL8 rr -- fake instruction: SRL8 BC/DE/HL/IX/IY
pub fn parse_srl8(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let _ = ('8', my_space0).parse_next(input)?;
    parse_srl8_arg(input)
}

/// The register-argument half of `parse_srl8`, shared with the `"SRL8"`
/// literal branch in `dispatch_token2` (`common.rs`) - reached via
/// `parse_single_token`'s wider, digit-inclusive leading-word scan, where
/// the `'8'` is already part of the scanned word (and any trailing
/// whitespace already trimmed by that scan), unlike `parse_srl8` above
/// (reached via `parse_token2`'s own alpha-only scan, which stops at `SRL`
/// and must hand-consume the literal `'8'` itself).
pub fn parse_srl8_arg(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let arg = alt((parse_register16, parse_indexregister16)).parse_next(input)?;
    let token = LocatedTokenInner::new_opcode(Mnemonic::Srl8, Some(arg), None);
    let warning =
        LocatedTokenInner::WarningWrapper(Box::new(token), FAKE_INSTRUCTION_WARNING.into());
    Ok(warning)
}

/// `JR` has four of the eight flag tests (NZ, Z, NC, C): another one is
/// refused here, where the source is read, on the flag itself. `JQ` takes the
/// eight: with one `JR` does not have it is assembled as a `JP`.
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_call_jp_or_jr(
    call_jp_or_jr: Mnemonic
) -> impl Fn(&mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    #[cfg_attr(target_arch = "wasm32", inline(never))]
    move |input: &mut InnerZ80Span| -> ModalResult<LocatedTokenInner, Z80ParserError> {
        let _start = *input;

        let before_flag = input.checkpoint();
        let flag_test = opt(parse_flag_test_located).parse_next(input)?;

        if let Some((flag, _)) = &flag_test {
            let _ = cut_err(
                parse_comma.context(StrContext::Expected(StrContextValue::CharLiteral(',')))
            )
            .parse_next(input)?;

            // (told once the comma is read: `jr p` alone is not this mistake)
            if matches!(call_jp_or_jr, Mnemonic::Jr) && !flag.is_for_relative_jump() {
                input.reset(&before_flag);
                return cut_err(fail.context(StrContext::Label("JR: wrong flag")).context(
                    StrContext::Expected(StrContextValue::Description(
                        "NZ, Z, NC or C (PO, PE, P and M are for JP, CALL and RET)"
                    ))
                ))
                .parse_next(input);
            }
        }

        let dst = cut_err(
            alt((

                    alt((
                        parse_hl_address,
                        parse_indexregister_address,
                        parse_register_hl,
                        parse_indexregister16
                    ))
                .verify(|_| call_jp_or_jr.is_jp() && flag_test.is_none()), // not possible for call and for jp/jr when there is flag
                parse_expr
            ))
            .context(match call_jp_or_jr {
                Mnemonic::Jp => StrContext::Label("JP: wrong parameter"),
                Mnemonic::Jr => StrContext::Label("JR: wrong parameter"),
                Mnemonic::Call => StrContext::Label("CALL: wrong parameter"),
                Mnemonic::Jq => StrContext::Label("JQ: wrong parameter"),
                _ => unreachable!()
            })
        )
        .parse_next(input)?;

        // Allow to parse JP HL as to be JP (HL) original notation is misleading
        let dst = match dst {
            LocatedDataAccess::IndexRegister16(reg, span) => {
                LocatedDataAccess::MemoryIndexRegister16(reg, span)
            },
            LocatedDataAccess::Register16(reg, span) => {
                LocatedDataAccess::MemoryRegister16(reg, span)
            },
            other => other
        };

        let flag_test = flag_test.map(|(f, span)| LocatedDataAccess::FlagTest(f, span.into()));

        let token = LocatedTokenInner::new_opcode(call_jp_or_jr, flag_test, Some(dst));

        // JQ is a fake instruction (JR if the target is in range, JP
        // otherwise) - flag it the same way every other fake instruction is
        // flagged, so LSP features keyed off `is_fake_instruction()` see it
        // too. JP/JR/CALL themselves are real instructions and stay
        // unwrapped.
        let token = if call_jp_or_jr.is_jq() {
            let disabled = input.state.options().disabled_warning_categories;
            if !disabled.contains(WarningCategory::FakeInstruction) {
                LocatedTokenInner::WarningWrapper(Box::new(token), FAKE_INSTRUCTION_WARNING.into())
            }
            else {
                token
            }
        }
        else {
            token
        };

        Ok(token)
    }
}

pub fn parse_nop(input: &mut InnerZ80Span) -> ModalResult<LocatedTokenInner, Z80ParserError> {
    let val = cut_err(
        opt(located_expr.map(LocatedDataAccess::from)).context(StrContext::Label(
            "Wrong argument. NOP expects an expression"
        ))
    )
    .parse_next(input)?;
    Ok(LocatedTokenInner::OpCode(Mnemonic::Nop, val, None, None))
}

/// Parse (C) used in in/out
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_portc(input: &mut InnerZ80Span) -> ModalResult<LocatedDataAccess, Z80ParserError> {
    let span = alt((
        (b'(', my_space0, parse_register_c, my_space0, b')'),
        (b'[', my_space0, parse_register_c, my_space0, b']')
    ))
    .take()
    .parse_next(input)?;
    let span = (*input).update_slice(span);

    Ok(LocatedDataAccess::PortC(span.into()))
}

/// Parse (nn) used in in/out
#[cfg_attr(not(target_arch = "wasm32"), inline)]
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn parse_portnn(input: &mut InnerZ80Span) -> ModalResult<LocatedDataAccess, Z80ParserError> {
    let (address, span) = alt((
        delimited("(", located_expr, preceded(my_space0, ")")),
        delimited("[", located_expr, preceded(my_space0, "]"))
    ))
    .with_taken()
    .parse_next(input)?;
    let span = (*input).update_slice(span);

    Ok(LocatedDataAccess::PortN(address, span.into()))
}

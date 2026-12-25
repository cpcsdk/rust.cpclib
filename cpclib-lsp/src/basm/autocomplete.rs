//! Completion for assembly files.
//!
//! The first half of this file is the semantic completion model: operand-type
//! bitflags, the per-instruction operand table, and cursor-context analysis.
//! The second half is the analyzer entry point that renders the candidates
//! into LSP `CompletionItem`s.

use std::sync::Arc;

use cpclib_asm::parser::obtained::MayHaveSpan;
use tower_lsp::lsp_types::*;

use super::AssemblyAnalyzer;
use super::parse::ParseFreshness;
use super::token::{DIRECTIVE_FILE_ARGS, SNASET_FLAGS, is_ident_byte};
use crate::common::document::Document;

// Semantic completion context for Z80 assembly.
//
// Determines whether the cursor is in "mnemonic/directive" position
// (first token on the statement) or in an "operand" position (after
// the mnemonic, for instruction argument N).

// ─── Operand type flags ───────────────────────────────────────────────────────

pub const T_R8: u32 = 1 << 0; // A B C D E H L
pub const T_R16: u32 = 1 << 1; // BC DE HL SP
pub const T_R16_QQ: u32 = 1 << 2; // BC DE HL AF (PUSH/POP)
pub const T_IX: u32 = 1 << 3; // IX
pub const T_IY: u32 = 1 << 4; // IY
pub const T_COND4: u32 = 1 << 5; // NZ Z NC C  (for JR)
pub const T_COND8: u32 = 1 << 6; // NZ Z NC C PE PO P M  (for JP/CALL/RET)
pub const T_EXPR: u32 = 1 << 7; // any expression / label / numeric literal
pub const T_MEM_HL: u32 = 1 << 8; // (HL)
pub const T_MEM_IX: u32 = 1 << 9; // (IX+n) or (IY+n)
pub const T_MEM_BC: u32 = 1 << 10; // (BC)
pub const T_MEM_DE: u32 = 1 << 11; // (DE)
pub const T_MEM_NN: u32 = 1 << 12; // (nn) — direct address
pub const T_A: u32 = 1 << 13; // A specifically
pub const T_HL: u32 = 1 << 14; // HL specifically
pub const T_I: u32 = 1 << 15; // I register
pub const T_R_REG: u32 = 1 << 16; // R register (memory refresh)
pub const T_AF_ALT: u32 = 1 << 17; // AF'
pub const T_SP: u32 = 1 << 18; // SP specifically
pub const T_DE: u32 = 1 << 19; // DE specifically
pub const T_BIT: u32 = 1 << 20; // literal bit number 0-7 (BIT/SET/RES)
pub const T_PORT_N: u32 = 1 << 21; // (n) — port address for IN/OUT
pub const T_PORT_C: u32 = 1 << 22; // (C) — port via BC

// Shorthand composites used in the table
const R8_MEM: u32 = T_R8 | T_MEM_HL | T_MEM_IX; // r or (HL) or (IX+d)
const R8_MEM_IMM: u32 = T_R8 | T_MEM_HL | T_MEM_IX | T_EXPR;

// ─── Instruction operand table ────────────────────────────────────────────────
//
// Each entry is (MNEMONIC_UPPER, &[slot0_mask, slot1_mask, …]).
// An empty slice means the instruction takes no operands.
// A mask of 0 means "not expected here" — completions fall back to defaults.

static INSTR_OPERANDS: &[(&str, &[u32])] = &[
    // No-operand instructions
    ("CCF", &[]),
    ("CPD", &[]),
    ("CPDR", &[]),
    ("CPI", &[]),
    ("CPIR", &[]),
    ("CPL", &[]),
    ("DAA", &[]),
    ("DI", &[]),
    ("EI", &[]),
    ("EXA", &[]), // EX AF,AF' alias
    ("EXX", &[]),
    ("HALT", &[]),
    ("IND", &[]),
    ("INDR", &[]),
    ("INI", &[]),
    ("INIR", &[]),
    ("LDD", &[]),
    ("LDDR", &[]),
    ("LDI", &[]),
    ("LDIR", &[]),
    ("NEG", &[]),
    ("NOP", &[]),
    ("OTDR", &[]),
    ("OTIR", &[]),
    ("OUTD", &[]),
    ("OUTI", &[]),
    ("RETI", &[]),
    ("RETN", &[]),
    ("RLA", &[]),
    ("RLCA", &[]),
    ("RLD", &[]),
    ("RRA", &[]),
    ("RRCA", &[]),
    ("RRD", &[]),
    ("SCF", &[]),
    // Single-operand 8-bit ALU (operate on A implicitly)
    ("SUB", &[R8_MEM_IMM]),
    ("AND", &[R8_MEM_IMM]),
    ("OR", &[R8_MEM_IMM]),
    ("XOR", &[R8_MEM_IMM]),
    ("CP", &[R8_MEM_IMM]),
    // ADC / SBC — two forms: ADC A,r or ADC HL,rr
    ("ADC", &[T_R8 | T_HL, R8_MEM_IMM | T_R16]),
    ("SBC", &[T_R8 | T_HL, R8_MEM_IMM | T_R16]),
    // ADD — ADD A,r  or  ADD HL,rr  or  ADD IX,rr
    (
        "ADD",
        &[T_A | T_HL | T_IX | T_IY, R8_MEM_IMM | T_R16 | T_IX | T_IY]
    ),
    // INC / DEC — 8-bit or 16-bit or (HL) or (IX+n)
    ("INC", &[T_R8 | T_MEM_HL | T_MEM_IX | T_R16 | T_IX | T_IY]),
    ("DEC", &[T_R8 | T_MEM_HL | T_MEM_IX | T_R16 | T_IX | T_IY]),
    // RL / RLC / RR / RRC / SLA / SRA / SRL / SLL etc.
    ("RL", &[R8_MEM]),
    ("RLC", &[R8_MEM]),
    ("RR", &[R8_MEM]),
    ("RRC", &[R8_MEM]),
    ("SLA", &[R8_MEM]),
    ("SLL", &[R8_MEM]),
    ("SRA", &[R8_MEM]),
    ("SRL", &[R8_MEM]),
    // BIT / SET / RES — b, r
    ("BIT", &[T_BIT, R8_MEM]),
    ("SET", &[T_BIT, R8_MEM]),
    ("RES", &[T_BIT, R8_MEM]),
    // PUSH / POP
    ("PUSH", &[T_R16_QQ | T_IX | T_IY]),
    ("POP", &[T_R16_QQ | T_IX | T_IY]),
    // LD — most complex; first slot accepts almost anything
    (
        "LD",
        &[
            T_R8 | T_R16
                | T_IX
                | T_IY
                | T_MEM_HL
                | T_MEM_IX
                | T_MEM_BC
                | T_MEM_DE
                | T_MEM_NN
                | T_I
                | T_R_REG
                | T_SP,
            T_R8 | T_R16 | T_IX | T_IY | T_MEM_HL | T_MEM_IX | T_EXPR | T_I | T_R_REG
        ]
    ),
    // EX — EX DE,HL  /  EX AF,AF'  /  EX (SP),HL or IX or IY
    (
        "EX",
        &[T_DE | T_AF_ALT | T_MEM_HL, T_HL | T_AF_ALT | T_IX | T_IY]
    ),
    // JP — JP nn  /  JP cc,nn  /  JP HL  /  JP IX
    ("JP", &[T_COND8 | T_EXPR | T_HL | T_IX | T_IY, T_EXPR]),
    // JR — JR n  /  JR cc,n
    ("JR", &[T_COND4 | T_EXPR, T_EXPR]),
    // CALL
    ("CALL", &[T_COND8 | T_EXPR, T_EXPR]),
    // RET — RET  /  RET cc
    ("RET", &[T_COND8]),
    // DJNZ
    ("DJNZ", &[T_EXPR]),
    // RST — target address (fixed values, treat as expression)
    ("RST", &[T_EXPR]),
    // IM — 0, 1, or 2
    ("IM", &[T_EXPR]),
    // IN — IN A,(n)  /  IN r,(C)
    ("IN", &[T_R8, T_PORT_N | T_PORT_C]),
    // OUT — OUT (n),A  /  OUT (C),r
    ("OUT", &[T_PORT_N | T_PORT_C, T_R8 | T_EXPR])
];

// ─── Context analysis ─────────────────────────────────────────────────────────

/// Describes what the cursor is completing.
#[derive(Debug, Clone)]
pub enum CompletionContext {
    /// Cursor is still on the mnemonic/directive (or start of statement).
    MnemonicPosition,
    /// Cursor is in an operand of a Z80 instruction.
    InstructionOperand {
        mnemonic: String,
        /// 0 = first operand, 1 = second operand, etc.
        arg_index: usize
    },
    /// Cursor is in an argument of an assembler directive.
    DirectiveArgument {
        /// 0 = first argument, 1 = second argument, etc.
        arg_index: usize
    }
}

/// Convert a char-count column into a byte offset into `line`, clamping to
/// the line's length so an out-of-range cursor never lands mid-character.
/// `col` is a count of Rust `char`s (this crate's convention for a line
/// column), not bytes — `line.len()` is a byte length, so a raw
/// `line[..col]` slice panics as soon as any non-ASCII content precedes the
/// cursor.
fn byte_offset_for_col(line: &str, col: usize) -> usize {
    line.char_indices()
        .nth(col)
        .map(|(i, _)| i)
        .unwrap_or(line.len())
}

/// The statement being typed at the end of `before` (a line up to the
/// cursor): what follows the last `:` separator, a label with no colon at
/// the start of the line left out. `None` in a comment.
fn current_statement(before: &str) -> Option<&str> {
    let mut start = 0;
    let mut quote = None;
    let mut last = '\n';
    for (at, c) in before.char_indices() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (Some(_), _) => {},
            // the quote of `AF'` opens nothing
            (None, '\'') if last.is_ascii_alphanumeric() => {},
            (None, '"' | '\'') => quote = Some(c),
            (None, ';') => return None,
            (None, '/') if last == '/' => return None,
            (None, ':') => start = at + 1,
            _ => {}
        }
        last = c;
    }
    let statement = &before[start..];
    if start > 0 || statement.starts_with(char::is_whitespace) {
        return Some(statement);
    }
    let (word, rest) = split_first_word(statement);
    let is_label = word.len() < statement.len() && !is_mnemonic_or_directive(word);
    Some(if is_label { rest } else { statement })
}

/// The identifier `s` starts with.
fn first_word(s: &str) -> &str {
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    &s[..end]
}

fn is_mnemonic_or_directive(word: &str) -> bool {
    [
        cpclib_asm::lsp::Z80_INSTRUCTIONS,
        cpclib_asm::lsp::ASSEMBLER_DIRECTIVES_STANDALONE,
        cpclib_asm::lsp::ASSEMBLER_DIRECTIVES_START,
        cpclib_asm::lsp::ASSEMBLER_DIRECTIVES_END
    ]
    .iter()
    .flat_map(|words| words.iter())
    .any(|known| known.eq_ignore_ascii_case(word))
}

/// Analyse the current line up to `col` and return the completion context.
pub fn analyze_context(line: &str, col: usize) -> CompletionContext {
    let before = &line[..byte_offset_for_col(line, col)];

    let trimmed = current_statement(before).unwrap_or_default().trim_start();
    // Check for a label definition at start of line (word + ':' + optional whitespace)
    let stmt = skip_label_definition(trimmed);

    // Extract the first word (mnemonic or directive)
    let (mnemonic, rest) = split_first_word(stmt);
    if mnemonic.is_empty() {
        return CompletionContext::MnemonicPosition;
    }

    // If there is no whitespace immediately after the mnemonic, still completing it
    let has_space_after =
        stmt.len() > mnemonic.len() && stmt.as_bytes()[mnemonic.len()].is_ascii_whitespace();
    if !has_space_after {
        return CompletionContext::MnemonicPosition;
    }

    let mnemonic_upper = mnemonic.to_uppercase();

    // Check whether this is an instruction or a directive
    let is_instruction = INSTR_OPERANDS
        .iter()
        .any(|(m, _)| *m == mnemonic_upper.as_str())
        || cpclib_asm::lsp::Z80_INSTRUCTIONS
            .iter()
            .any(|m| m.to_uppercase() == mnemonic_upper);

    // Count commas outside parentheses/brackets to find arg_index
    let arg_index = count_arg_index(rest);

    if !is_instruction {
        return CompletionContext::DirectiveArgument { arg_index };
    }

    CompletionContext::InstructionOperand {
        mnemonic: mnemonic_upper,
        arg_index
    }
}

/// Return the operand type mask for `(mnemonic, arg_index)`.
///
/// * `None` — instruction not in the table (caller should fall back to a generic default).
/// * `Some(0)` — instruction is known but expects no operand at this position.
/// * `Some(mask)` — valid slot; `mask` describes what can appear here.
pub fn operand_mask(mnemonic: &str, arg_index: usize) -> Option<u32> {
    let (_, slots) = INSTR_OPERANDS.iter().find(|(m, _)| *m == mnemonic)?;
    // Known instruction: use declared mask, or 0 if beyond the declared operand count.
    Some(slots.get(arg_index).copied().unwrap_or(0))
}

// ─── Concrete completions from a mask ────────────────────────────────────────

/// 8-bit register names
pub const REGS_8: &[&str] = &["A", "B", "C", "D", "E", "H", "L"];
/// 16-bit register pair names
pub const REGS_16: &[&str] = &["BC", "DE", "HL", "SP"];
/// PUSH/POP register set
pub const REGS_QQ: &[&str] = &["BC", "DE", "HL", "AF"];
/// Conditions for JR
pub const COND4: &[&str] = &["NZ", "Z", "NC", "C"];
/// Full condition set for JP/CALL/RET
pub const COND8: &[&str] = &["NZ", "Z", "NC", "C", "PE", "PO", "P", "M"];
/// Bit numbers
pub const BIT_NUMS: &[&str] = &["0", "1", "2", "3", "4", "5", "6", "7"];

/// Returns the tokens (register names, conditions, synthetic literals) that
/// a given operand type mask implies.  Expressions/labels are not included here
/// because they come from the document — use `mask_accepts_expression` for that.
pub fn tokens_for_mask(mask: u32) -> Vec<(&'static str, &'static str)> {
    // (token, detail)
    let mut out: Vec<(&'static str, &'static str)> = Vec::new();
    if mask & T_R8 != 0 {
        for &r in REGS_8 {
            out.push((r, "8-bit register"));
        }
    }
    if mask & T_R16 != 0 {
        for &r in REGS_16 {
            if !out.iter().any(|(t, _)| *t == r) {
                out.push((r, "16-bit register"));
            }
        }
    }
    if mask & T_R16_QQ != 0 {
        for &r in REGS_QQ {
            if !out.iter().any(|(t, _)| *t == r) {
                out.push((r, "register (push/pop)"));
            }
        }
    }
    if mask & T_IX != 0 {
        out.push(("IX", "index register"));
    }
    if mask & T_IY != 0 {
        out.push(("IY", "index register"));
    }
    if mask & T_I != 0 {
        out.push(("I", "interrupt vector register"));
    }
    if mask & T_R_REG != 0 {
        out.push(("R", "memory refresh register"));
    }
    if mask & T_AF_ALT != 0 {
        out.push(("AF'", "alternate AF register"));
    }
    if mask & T_A != 0 && mask & T_R8 == 0 {
        // Only add A if not already included via T_R8
        out.push(("A", "accumulator"));
    }
    if mask & T_HL != 0 && mask & T_R16 == 0 {
        out.push(("HL", "16-bit register"));
    }
    if mask & T_SP != 0 && mask & T_R16 == 0 {
        out.push(("SP", "stack pointer"));
    }
    if mask & T_DE != 0 && mask & T_R16 == 0 {
        out.push(("DE", "16-bit register"));
    }
    if mask & T_COND4 != 0 {
        for &c in COND4 {
            if !out.iter().any(|(t, _)| *t == c) {
                out.push((c, "condition code"));
            }
        }
    }
    if mask & T_COND8 != 0 {
        for &c in COND8 {
            if !out.iter().any(|(t, _)| *t == c) {
                out.push((c, "condition code"));
            }
        }
    }
    if mask & T_MEM_HL != 0 {
        out.push(("(HL)", "memory via HL"));
    }
    if mask & T_MEM_IX != 0 {
        out.push(("(IX+n)", "indexed memory (IX)"));
        out.push(("(IY+n)", "indexed memory (IY)"));
    }
    if mask & T_MEM_BC != 0 {
        out.push(("(BC)", "memory via BC"));
    }
    if mask & T_MEM_DE != 0 {
        out.push(("(DE)", "memory via DE"));
    }
    if mask & T_MEM_NN != 0 {
        out.push(("(nn)", "direct address"));
    }
    if mask & T_PORT_N != 0 {
        out.push(("(n)", "port address"));
    }
    if mask & T_PORT_C != 0 {
        out.push(("(C)", "port via BC"));
    }
    if mask & T_BIT != 0 {
        for &b in BIT_NUMS {
            out.push((b, "bit number"));
        }
    }
    out
}

/// Returns `true` when this mask allows any expression (label, number, formula).
pub fn mask_accepts_expression(mask: u32) -> bool {
    mask & T_EXPR != 0
}

// ─── Private helpers ──────────────────────────────────────────────────────────

/// Skip a label definition that may appear at the start of a statement.
/// A label definition is a word immediately followed by `:` (optional space after).
fn skip_label_definition(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric()
            || bytes[i] == b'_'
            || bytes[i] == b'@'
            || bytes[i] == b'.')
    {
        i += 1;
    }
    if i == 0 || i >= bytes.len() {
        return s;
    }
    if bytes[i] == b':' {
        // Skip the colon and following whitespace
        let rest = &s[i + 1..];
        rest.trim_start()
    }
    else {
        s
    }
}

/// Split `s` at the first run of whitespace.
/// Returns `(first_word, rest_after_whitespace)`.
fn split_first_word(s: &str) -> (&str, &str) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let word = &s[..i];
    // skip whitespace
    let rest = s[i..].trim_start();
    (word, rest)
}

/// Count how many top-level commas appear in `s` (outside parentheses).
/// The result is the 0-based argument index of the token at the end of `s`.
fn count_arg_index(s: &str) -> usize {
    let mut depth: i32 = 0;
    let mut commas = 0usize;
    for b in s.bytes() {
        match b {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b',' if depth <= 0 => commas += 1,
            _ => {}
        }
    }
    commas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(line: &str, col: usize) -> CompletionContext {
        analyze_context(line, col)
    }

    #[test]
    fn empty_line_is_mnemonic_position() {
        assert!(matches!(ctx("", 0), CompletionContext::MnemonicPosition));
        assert!(matches!(ctx("   ", 2), CompletionContext::MnemonicPosition));
    }

    #[test]
    fn mid_mnemonic_is_mnemonic_position() {
        assert!(matches!(
            ctx("  LD", 4),
            CompletionContext::MnemonicPosition
        ));
        assert!(matches!(ctx("JP", 2), CompletionContext::MnemonicPosition));
    }

    #[test]
    fn after_mnemonic_space_is_operand0() {
        let c = ctx("  LD ", 5);
        assert!(matches!(
            c,
            CompletionContext::InstructionOperand { arg_index: 0, .. }
        ));
    }

    #[test]
    fn after_first_comma_is_operand1() {
        let c = ctx("  LD A,", 7);
        assert!(matches!(
            c,
            CompletionContext::InstructionOperand { arg_index: 1, .. }
        ));
    }

    #[test]
    fn comma_inside_parens_not_counted() {
        // BIT 3, — the "3" is not preceded by a nested comma
        let c = ctx("BIT 3,", 6);
        assert!(matches!(
            c,
            CompletionContext::InstructionOperand { arg_index: 1, .. }
        ));
    }

    #[test]
    fn label_before_mnemonic_is_skipped() {
        let c = ctx("loop: LD A,", 11);
        assert!(matches!(
            c,
            CompletionContext::InstructionOperand { arg_index: 1, .. }
        ));
    }

    #[test]
    fn directive_gives_directive_argument_context() {
        assert!(matches!(
            ctx("ORG ", 4),
            CompletionContext::DirectiveArgument { .. }
        ));
        assert!(matches!(
            ctx("DEFB ", 5),
            CompletionContext::DirectiveArgument { .. }
        ));
    }

    #[test]
    fn ld_operand0_mask_has_r8_and_r16() {
        let m = operand_mask("LD", 0).unwrap();
        assert!(m & T_R8 != 0);
        assert!(m & T_R16 != 0);
    }

    #[test]
    fn push_operand0_has_qq_not_sp() {
        let m = operand_mask("PUSH", 0).unwrap();
        assert!(m & T_R16_QQ != 0);
        // SP is not in the qq set for PUSH
        assert!(m & T_SP == 0);
    }

    #[test]
    fn jp_operand0_has_full_conditions() {
        let m = operand_mask("JP", 0).unwrap();
        assert!(m & T_COND8 != 0);
        // JP also accepts a direct address (expression)
        assert!(m & T_EXPR != 0);
    }

    #[test]
    fn bit_operand0_has_bit_numbers() {
        let m = operand_mask("BIT", 0).unwrap();
        assert!(m & T_BIT != 0);
        assert!(m & T_R8 == 0);
    }

    #[test]
    fn bit_operand1_has_r8_and_mem() {
        let m = operand_mask("BIT", 1).unwrap();
        assert!(m & T_R8 != 0);
        assert!(m & T_MEM_HL != 0);
    }

    #[test]
    fn no_operand_instructions_have_no_mask() {
        assert_eq!(operand_mask("NOP", 0), Some(0));
        assert_eq!(operand_mask("EI", 0), Some(0));
    }

    // Regression tests for a char/byte-boundary panic: a non-ASCII character
    // (e.g. an accented letter in a comment) before the cursor used to make
    // `&line[..col]` slice mid-character and panic.
    #[test]
    fn analyze_context_does_not_panic_on_non_ascii_prefix() {
        let line = "café ld a,";
        // `col` counts chars, so 10 lands right after the trailing comma,
        // past the multi-byte 'é' — a raw byte slice at this index would
        // land mid-character and panic.
        ctx(line, 10);
    }

    #[test]
    fn the_statement_being_typed_is_the_last_one() {
        for (before, statement) in [
            (" or a : re", Some(" re")),
            (" ld a,':' : l", Some(" l")),
            (" ex af,af' : l", Some(" l")),
            ("start: ld a,", Some(" ld a,")),
            ("start ld a,", Some("ld a,")),
            ("ld a,", Some("ld a,")),
            ("star", Some("star")),
            (" macro_call a", Some(" macro_call a")),
            (" ld a,1 ; l", None),
            (" nop // l", None),
            (" db \"; l", Some(" db \"; l"))
        ] {
            assert_eq!(current_statement(before), statement, "{before}");
        }
        let line = " ld a,b : ld h";
        assert!(matches!(
            ctx(line, line.len()),
            CompletionContext::InstructionOperand { mnemonic, arg_index: 0 } if mnemonic == "LD"
        ));
        assert_eq!(
            typed_operands_before(" cp 1 : ld h,", 13),
            typed_operands_before(" ld h,", 6)
        );
    }

    #[test]
    fn typed_operands_before_does_not_panic_on_non_ascii_prefix() {
        let line = "; café\nld a,b";
        typed_operands_before(line, line.chars().count());
    }

    #[test]
    fn byte_offset_for_col_lands_on_a_char_boundary() {
        let line = "café";
        // 3 chars in ('c','a','f') lands right before the 2-byte 'é'.
        assert_eq!(byte_offset_for_col(line, 3), 3);
        // Past the end clamps to the byte length, not the char count.
        assert_eq!(byte_offset_for_col(line, 100), line.len());
    }
}

// ─── Generated tables ─────────────────────────────────────────────────────────

// `INSTR_FORMS`: valid instruction forms from data/timings.txt.
include!(concat!(env!("OUT_DIR"), "/instr_forms_generated.rs"));

// `SNIPPETS`: completion snippets shared with the Zed extension.
include!(concat!(env!("OUT_DIR"), "/snippets_generated.rs"));

// ─── Case handling ────────────────────────────────────────────────────────────

/// Case preference derived from what the user already typed.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum CasePref {
    /// Prefix starts with a lowercase letter → complete in lowercase.
    Lower,
    /// Prefix starts with an uppercase letter, or no letter typed yet.
    Upper
}

/// Look at the identifier characters just before `col` and decide the case;
/// with none typed yet, at the last letter before them (the mnemonic's).
pub(super) fn case_pref_at(line: &str, col: usize) -> CasePref {
    let bytes = line.as_bytes();
    let col = col.min(bytes.len());
    let mut start = col;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    let letter = |b: &&u8| b.is_ascii_alphabetic();
    let typed = bytes[start..col].iter().find(letter);
    match typed.or_else(|| bytes[..start].iter().rfind(letter)) {
        Some(b) if b.is_ascii_lowercase() => CasePref::Lower,
        _ => CasePref::Upper
    }
}

fn apply_case(s: &str, pref: CasePref) -> String {
    match pref {
        CasePref::Lower => s.to_lowercase(),
        CasePref::Upper => s.to_uppercase()
    }
}

/// Does the identifier-like run ending at `col` (the partial word currently
/// being completed) itself start with `.`? True only for a bare local-label
/// reference typed directly (`.foo`) - an already-qualified reference being
/// typed out (`owner.foo`) scans back past the dot to `owner`'s own first
/// character (identifier scanning doesn't stop at `.`, matching how
/// `collect_symbols` qualifies locals as one unbroken `"{owner}{.foo}"`
/// run), so it's correctly *not* flagged as dotted here.
fn word_before_cursor_is_dotted(line: &str, col: usize) -> bool {
    let bytes = line.as_bytes();
    let col = col.min(bytes.len());
    let mut start = col;
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    start < col && bytes[start] == b'.'
}

// ─── Instruction-form matching (data-driven operand filtering) ───────────────

/// Does the already-typed operand `typed` (trimmed) match the form pattern
/// class `pattern` (both lowercase)?
fn operand_matches(pattern: &str, typed: &str) -> bool {
    let typed = typed.trim();
    if typed.is_empty() {
        return false;
    }
    let squeezed: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
    match pattern {
        "r" | "r'" => matches!(squeezed.as_str(), "a" | "b" | "c" | "d" | "e" | "h" | "l"),
        "rr" => matches!(squeezed.as_str(), "bc" | "de" | "hl" | "sp"),
        "qq" => matches!(squeezed.as_str(), "bc" | "de" | "hl" | "af"),
        "cc" => matches!(squeezed.as_str(), "nz" | "z" | "nc" | "c"),
        "ccc" => {
            matches!(
                squeezed.as_str(),
                "nz" | "z" | "nc" | "c" | "po" | "pe" | "p" | "m"
            )
        },
        "(ix+n)" => squeezed.starts_with("(ix") || squeezed.starts_with("(iy"),
        "(nn)" => {
            squeezed.starts_with('(')
                && !matches!(squeezed.as_str(), "(hl)" | "(bc)" | "(de)" | "(c)" | "(sp)")
                && !squeezed.starts_with("(ix")
                && !squeezed.starts_with("(iy")
        },
        "(n)" => squeezed.starts_with('(') && squeezed.ends_with(')'),
        "ix" => squeezed == "ix" || squeezed == "iy",
        "n" | "nn" | "ttt" => {
            // An expression: anything that is not a register/condition/indirection.
            !squeezed.starts_with('(')
                && !matches!(
                    squeezed.as_str(),
                    "a" | "b"
                        | "c"
                        | "d"
                        | "e"
                        | "h"
                        | "l"
                        | "i"
                        | "r"
                        | "bc"
                        | "de"
                        | "hl"
                        | "sp"
                        | "af"
                        | "af'"
                        | "ix"
                        | "iy"
                        | "nz"
                        | "z"
                        | "nc"
                        | "po"
                        | "pe"
                        | "p"
                        | "m"
                )
        },
        lit => squeezed == lit
    }
}

/// Suggestions implied by one form-pattern class for the slot being completed.
/// Returns `(concrete tokens, accepts_expression)`.
fn pattern_candidates(pattern: &str) -> (Vec<(&'static str, &'static str)>, bool) {
    match pattern {
        "r" | "r'" => {
            (
                REGS_8.iter().map(|r| (*r, "8-bit register")).collect(),
                false
            )
        },
        "rr" => {
            (
                REGS_16.iter().map(|r| (*r, "16-bit register")).collect(),
                false
            )
        },
        "qq" => {
            (
                REGS_QQ
                    .iter()
                    .map(|r| (*r, "register (push/pop)"))
                    .collect(),
                false
            )
        },
        "cc" => {
            (
                COND4.iter().map(|c| (*c, "condition code")).collect(),
                false
            )
        },
        "ccc" => {
            (
                COND8.iter().map(|c| (*c, "condition code")).collect(),
                false
            )
        },
        "ttt" => {
            (
                vec![
                    ("&00", "RST vector"),
                    ("&08", "RST vector"),
                    ("&10", "RST vector"),
                    ("&18", "RST vector"),
                    ("&20", "RST vector"),
                    ("&28", "RST vector"),
                    ("&30", "RST vector"),
                    ("&38", "RST vector"),
                ],
                false
            )
        },
        "n" | "nn" => (Vec::new(), true),
        "(hl)" => (vec![("(HL)", "memory via HL")], false),
        "(bc)" => (vec![("(BC)", "memory via BC")], false),
        "(de)" => (vec![("(DE)", "memory via DE")], false),
        "(sp)" => (vec![("(SP)", "memory via SP")], false),
        "(c)" => (vec![("(C)", "port via BC")], false),
        "(n)" => (vec![("(n)", "port address")], true),
        "(nn)" => (vec![("(nn)", "direct address")], true),
        "(ix+n)" => {
            (
                vec![
                    ("(IX+n)", "indexed memory (IX)"),
                    ("(IY+n)", "indexed memory (IY)"),
                ],
                false
            )
        },
        "ix" => {
            (
                vec![("IX", "index register"), ("IY", "index register")],
                false
            )
        },
        "a" => (vec![("A", "accumulator")], false),
        "hl" => (vec![("HL", "16-bit register")], false),
        "de" => (vec![("DE", "16-bit register")], false),
        "sp" => (vec![("SP", "stack pointer")], false),
        "af" => (vec![("AF", "16-bit register")], false),
        "af'" => (vec![("AF'", "alternate AF register")], false),
        "i" => (vec![("I", "interrupt vector register")], false),
        "b" => (BIT_NUMS.iter().map(|b| (*b, "bit number")).collect(), false),
        "0" => (vec![("0", "interrupt mode")], false),
        "1" => (vec![("1", "interrupt mode")], false),
        "2" => (vec![("2", "interrupt mode")], false),
        _ => (Vec::new(), false)
    }
}

/// Special case: `r` in `LD A,R` / `LD R,A` is the memory-refresh register.
fn form_is_refresh_ld(operands: &[&str]) -> bool {
    operands == ["a", "r"] || operands == ["r", "a"]
}

/// Candidates for `slot` of `mnemonic`, restricted to the instruction forms
/// whose earlier operands match what has already been typed.
///
/// Returns `None` when the mnemonic has no entry in the generated form table
/// (caller falls back to the coarse `INSTR_OPERANDS` masks).
pub(super) fn form_slot_candidates(
    mnemonic_upper: &str,
    typed_args: &[String],
    slot: usize
) -> Option<(Vec<(&'static str, &'static str)>, bool)> {
    let forms: Vec<&(&str, &[&str])> = INSTR_FORMS
        .iter()
        .filter(|(m, _)| *m == mnemonic_upper)
        .collect();
    if forms.is_empty() {
        return None;
    }

    let mut tokens: Vec<(&'static str, &'static str)> = Vec::new();
    let mut accepts_expr = false;

    for (_, operands) in forms {
        if operands.len() <= slot {
            continue;
        }
        // All already-typed operands must match this form.
        let matches_typed = typed_args.iter().take(slot).enumerate().all(|(i, typed)| {
            operands
                .get(i)
                .is_some_and(|pattern| operand_matches(pattern, typed))
        });
        if !matches_typed {
            continue;
        }

        let pattern = operands[slot];
        let (mut cands, expr) = pattern_candidates(pattern);
        if pattern == "r" && form_is_refresh_ld(operands) {
            cands.push(("R", "memory refresh register"));
        }
        accepts_expr |= expr;
        for c in cands {
            if !tokens.iter().any(|(t, _)| *t == c.0) {
                tokens.push(c);
            }
        }
    }

    Some((tokens, accepts_expr))
}

/// Split the operand region of the statement (after the mnemonic, up to the
/// cursor) at top-level commas. The last element is the in-progress operand.
pub(super) fn typed_operands_before(line: &str, col: usize) -> Vec<String> {
    let before = &line[..byte_offset_for_col(line, col)];
    let trimmed = current_statement(before).unwrap_or_default().trim_start();

    // Skip an optional label definition.
    let stmt = {
        let bytes = trimmed.as_bytes();
        let mut i = 0;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric()
                || bytes[i] == b'_'
                || bytes[i] == b'@'
                || bytes[i] == b'.')
        {
            i += 1;
        }
        if i > 0 && i < bytes.len() && bytes[i] == b':' {
            trimmed[i + 1..].trim_start()
        }
        else {
            trimmed
        }
    };

    // Skip the mnemonic itself.
    let rest = match stmt.split_once(char::is_whitespace) {
        Some((_, r)) => r,
        None => return Vec::new()
    };

    let mut parts: Vec<String> = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in rest.chars() {
        match ch {
            '(' | '[' => {
                depth += 1;
                cur.push(ch);
            },
            ')' | ']' => {
                depth -= 1;
                cur.push(ch);
            },
            ',' if depth <= 0 => {
                parts.push(cur.trim().to_lowercase());
                cur.clear();
            },
            _ => cur.push(ch)
        }
    }
    parts.push(cur.trim().to_lowercase());
    parts
}

impl AssemblyAnalyzer {
    /// Backwards-compatible entry point: completion using only the current
    /// document. Only exercised by this module's own tests - the real LSP
    /// `completion` request (`server::backend`) always has the document set
    /// on hand and calls `completion_with_documents` directly so other open
    /// Assembly buffers' labels are offered too.
    #[allow(dead_code)]
    pub fn completion(&self, document: &Document, position: Position) -> Vec<CompletionItem> {
        self.completion_with_documents(document, position, &[])
    }

    /// Provide context-aware completion suggestions.
    ///
    /// * **Mnemonic position** (start of statement): instructions + directives
    ///   + labels + snippets. Registers are excluded here.
    /// * **Instruction operand**: only the operands valid for that argument
    ///   slot *given the operands already typed* (driven by the instruction
    ///   form table generated from `data/timings.txt`), plus labels when the
    ///   slot accepts an expression.
    /// * **Directive argument**: filenames (quoted) for file-based directives,
    ///   labels / document symbols otherwise.
    ///
    /// Keyword-like completions follow the case the user started typing.
    /// `other_documents` supplies labels from the other open assembly files.
    pub fn completion_with_documents(
        &self,
        document: &Document,
        position: Position,
        other_documents: &[Document]
    ) -> Vec<CompletionItem> {
        let line = document.line(position.line as usize).unwrap_or_default();
        let col = position.character as usize;
        if current_statement(&line[..byte_offset_for_col(&line, col)]).is_none() {
            // nothing is offered in a comment
            return Vec::new();
        }
        let ctx = analyze_context(&line, col);
        let case = case_pref_at(&line, col);
        // Whether the identifier currently being typed itself starts with
        // `.` — basm's own bare-local-label marker, resolvable only within
        // the enclosing global label's scope. Anything else (a plain global
        // name, or an already-qualified `owner.local` being typed out) is a
        // fully-qualified-or-global reference, valid from anywhere, so only
        // *this* case should ever restrict candidates to the current scope.
        let completing_a_dotted_reference = word_before_cursor_is_dotted(&line, col);
        let symbol_range = current_ident_range(&line, position);

        // Symbols (labels, EQU constants, macros) from this document, every
        // other open assembly document, and every file this document
        // INCLUDEs/INCBINs/BINCLUDEs (on-disk or an embedded `inner://...`
        // resource) — read straight from disk/the embedded asset table even
        // when never opened by the editor. Some completion contexts below
        // (a bare register/condition operand, a filename or `SNASET` flag
        // argument) can never use this, so it's computed lazily, only at the
        // specific points that actually consume it — avoiding the full
        // per-document listing walk entirely for those contexts, and hitting
        // `collect_symbols_cached` (rather than a fresh walk every keystroke)
        // for every document actually visited.
        let collect_doc_symbols = || -> Vec<(String, String)> {
            let mut doc_symbols: Vec<(String, String)> = if completing_a_dotted_reference {
                self.scope_filtered_symbols(document, position.line)
            }
            else {
                // Typing a plain/qualified reference (e.g. `gl` towards
                // `global1.g1l1`) - every local label, from every scope, is
                // fair game (each only ever offered in its qualified form
                // here), same as any other symbol kind.
                self.collect_symbols_cached(document, ParseFreshness::ToleratesStale)
            };
            // A `Vec` scan per candidate symbol against everything
            // accumulated so far would be O(total-symbols²) across
            // `other_documents` and every include - kept as a `HashSet` of
            // names seen so far instead, so each candidate is an O(1) check.
            let mut seen: std::collections::HashSet<String> =
                doc_symbols.iter().map(|(s, _)| s.clone()).collect();
            for other in other_documents {
                let fname = other
                    .uri
                    .path_segments()
                    .and_then(|mut s| s.next_back())
                    .unwrap_or("")
                    .to_string();
                for (sym, detail) in
                    self.collect_symbols_cached(other, ParseFreshness::ToleratesStale)
                {
                    if seen.insert(sym.clone()) {
                        doc_symbols.push((sym, format!("{detail} ({fname})")));
                    }
                }
            }
            for (fname, sym, detail) in self.collect_symbols_from_includes(document) {
                if seen.insert(sym.clone()) {
                    doc_symbols.push((sym, format!("{detail} ({fname})")));
                }
            }
            doc_symbols
        };

        let mut completions = Vec::new();

        match ctx {
            CompletionContext::MnemonicPosition => {
                for mnemonic in cpclib_asm::lsp::Z80_INSTRUCTIONS {
                    completions.push(keyword_item(mnemonic, "Z80 instruction", case));
                }
                for (directives, generic_detail) in [
                    (
                        cpclib_asm::lsp::ASSEMBLER_DIRECTIVES_STANDALONE,
                        "assembler directive"
                    ),
                    (
                        cpclib_asm::lsp::ASSEMBLER_DIRECTIVES_START,
                        "block-start directive"
                    ),
                    (
                        cpclib_asm::lsp::ASSEMBLER_DIRECTIVES_END,
                        "block-end directive"
                    )
                ] {
                    for d in directives {
                        let detail = super::token::directive_first_doc_line(&d.to_uppercase())
                            .unwrap_or_else(|| generic_detail.to_string());
                        completions.push(keyword_item(d, &detail, case));
                    }
                }
                // Labels / macros — macros can be invoked like mnemonics.
                for (sym, detail) in &collect_doc_symbols() {
                    completions.push(symbol_item(sym, detail, symbol_range));
                }
                // Snippets (shared with the Zed extension).
                for (prefix, description, body) in SNIPPETS {
                    completions.push(CompletionItem {
                        label: prefix.to_string(),
                        kind: Some(CompletionItemKind::SNIPPET),
                        detail: Some(description.to_string()),
                        insert_text: Some(body.to_string()),
                        insert_text_format: Some(InsertTextFormat::SNIPPET),
                        ..Default::default()
                    });
                }
            },

            CompletionContext::InstructionOperand {
                ref mnemonic,
                arg_index
            } => {
                let typed = typed_operands_before(&line, col);

                match form_slot_candidates(mnemonic, &typed, arg_index) {
                    Some((tokens, accepts_expr)) => {
                        for (token, detail) in tokens {
                            completions.push(operand_item(token, detail, case));
                        }
                        if accepts_expr {
                            for (sym, detail) in &collect_doc_symbols() {
                                completions.push(symbol_item(sym, detail, symbol_range));
                            }
                        }
                    },
                    None => {
                        // Instruction not in the form table → coarse masks.
                        let mask = match operand_mask(mnemonic, arg_index) {
                            Some(m) => m,
                            None => T_R8 | T_R16 | T_IX | T_IY | T_COND8 | T_EXPR
                        };
                        for (token, detail) in tokens_for_mask(mask) {
                            completions.push(operand_item(token, detail, case));
                        }
                        if mask_accepts_expression(mask) {
                            for (sym, detail) in &collect_doc_symbols() {
                                completions.push(symbol_item(sym, detail, symbol_range));
                            }
                        }
                    }
                }
            },

            CompletionContext::DirectiveArgument { arg_index } => {
                let directive = first_statement_word(&line).unwrap_or_default();
                if DIRECTIVE_FILE_ARGS.contains(&directive.as_str()) {
                    completions.extend(directive_filename_completions(
                        document,
                        &line,
                        position.line,
                        col
                    ));
                }
                else if directive.eq_ignore_ascii_case("SNASET") && arg_index == 0 {
                    // SNASET's first argument (the flag being set) only
                    // accepts a specific, documented list of names - offer
                    // exactly those, not arbitrary symbols/expressions.
                    completions.extend(snaset_flag_completions());
                }
                else {
                    // Directives accept any expression — offer symbols.
                    for (sym, detail) in &collect_doc_symbols() {
                        completions.push(symbol_item(sym, detail, symbol_range));
                    }
                }
            }
        }

        completions
    }

    /// Collect `(name, detail)` for labels / EQU / assigns / macros of a document.
    ///
    /// Falls back to a text scan when the document does not parse — which is
    /// the common case while the user is mid-typing the very line being
    /// completed.
    ///
    /// `freshness` picks between `parse_document_for_completion` (may serve
    /// a stale-but-cached parse) and plain `parse_document` (always exact)
    /// - see `ParseFreshness`'s own doc comment for which callers may use
    /// which, and why (measured: ~99ms to re-parse a real 3755-line file on
    /// every keystroke, versus ~0.6ms once already parsed - the saving
    /// `ToleratesStale` exists for).
    pub(super) fn collect_symbols(
        &self,
        document: &Document,
        freshness: ParseFreshness
    ) -> Vec<(String, String)> {
        let parsed = match freshness {
            ParseFreshness::ToleratesStale => self.parse_document_for_completion(document),
            ParseFreshness::ExactVersionOnly => self.parse_document(document)
        };
        let Ok(listing) = parsed
        else {
            return collect_symbols_by_text(document);
        };
        let mut syms = Vec::new();
        // Qualifies a local (`.foo` → `parent.foo`) against its owning
        // global's scope - the same shared primitive the outline
        // (`symbols.rs`) and the label-reference index
        // (`references_lens.rs`) use, so all three agree on what a local's
        // "real" qualified name is. See `qualify_local_at_line`'s own doc
        // comment for why this - not a running "last label seen" tracker -
        // is the correct one.
        let scopes = super::token::global_label_scopes(listing.iter());
        for token in super::token::flatten_listing(listing.iter()) {
            let Some(def) = super::token::classify_definition(token)
            else {
                continue;
            };
            match def {
                super::token::Definition::Label { name: raw } => {
                    let (line_1based, _) = token.span().relative_line_and_column();
                    let line = line_1based.saturating_sub(1) as u32;
                    let display = super::token::qualify_local_at_line(&scopes, line, raw)
                        .unwrap_or_else(|| raw.to_string());
                    syms.push((display, "label".to_string()));
                },
                super::token::Definition::Equ {
                    name,
                    value_display
                }
                | super::token::Definition::Assign {
                    name,
                    value_display
                } => {
                    syms.push((name.to_string(), value_display));
                },
                super::token::Definition::MacroDefinition { name } => {
                    syms.push((name.to_string(), "macro".to_string()));
                },
                super::token::Definition::FunctionDefinition { name } => {
                    syms.push((name.to_string(), "function".to_string()));
                },
                super::token::Definition::Module { name } => {
                    syms.push((name.to_string(), "module".to_string()));
                },
                // A section name defined via `RANGE`/`DEFSECTION start, stop,
                // name` — the only valid values for a `SECTION` directive's
                // argument, but offered alongside every other symbol kind
                // here rather than only there, consistent with how EQU
                // constants and macros are already offered everywhere too.
                super::token::Definition::Section {
                    name, start, stop, ..
                } => {
                    syms.push((name, format!("section {start}..{stop}")));
                }
            }
        }
        syms
    }

    /// `collect_symbols`, cached per `(document.uri, document.version)` -
    /// same shape and eviction (`evict`, on `textDocument/didClose`) as
    /// `env_cache`/`local_env_cache`. See `symbols_cache`'s own doc comment
    /// (`basm/mod.rs`) for why this matters most for *other* open documents
    /// during completion, not the one actively being typed in.
    ///
    /// This cache itself always stays keyed by the *exact* version - a miss
    /// here just means "recompute", and `freshness` (forwarded to
    /// `collect_symbols`) is what decides how expensive that recompute is
    /// allowed to be.
    pub(super) fn collect_symbols_cached(
        &self,
        document: &Document,
        freshness: ParseFreshness
    ) -> Vec<(String, String)> {
        if let Some(entry) = self.symbols_cache.get(&document.uri)
            && entry.0 == document.version
        {
            return (*entry.1).clone();
        }
        let syms = self.collect_symbols(document, freshness);
        self.symbols_cache.insert(
            document.uri.clone(),
            (document.version, Arc::new(syms.clone()))
        );
        syms
    }

    /// `collect_symbols_cached(document)`, with local-label entries
    /// (qualified as `"{owner}{.name}"` by `collect_symbols`, via the same
    /// `qualify_local_at_line` this function's own `scopes` come from - so
    /// the two always agree on what counts as an "owner") restricted to the
    /// global label whose scope contains `line` — matching basm's own
    /// resolution rule for a bare `.name` reference. Each kept local label
    /// is offered in both its bare (`.name`) and qualified (`owner.name`)
    /// form; every other entry (global labels, `EQU`/assign constants,
    /// macros, modules, sections, and a local with no enclosing global
    /// label at all - shown bare, with nothing to qualify it against, same
    /// as the outline) passes through unchanged, since `filter_locals_to_owner`
    /// only ever restricts an entry that actually names a *recognized*
    /// owner.
    ///
    /// Only scope-filters when `document` currently parses cleanly: unlike
    /// `parse_cache`'s other consumers, `LocatedListing::deref` (which
    /// `.iter()` needs) panics on the `Err` case for this parse path — it
    /// only ever wraps `ParseResult::FailureComplete`, never a partial
    /// listing — so, exactly like `collect_symbols`'s own text-scan
    /// fallback, a parse error here means "can't determine scope," not "no
    /// scope": every entry passes through unfiltered rather than risking a
    /// panic or hiding valid completions while the cursor's own line is
    /// still mid-edit.
    fn scope_filtered_symbols(&self, document: &Document, line: u32) -> Vec<(String, String)> {
        let all = self.collect_symbols_cached(document, ParseFreshness::ToleratesStale);

        // When the document doesn't parse (e.g. a line like `jr nc, .` is
        // still mid-typed - a bare trailing `.` isn't a complete operand),
        // `collect_symbols_cached` itself already fell back to
        // `collect_symbols_by_text`, which qualifies dot-locals against the
        // last seen global label exactly like the AST path does - so the
        // same scoping filter below still applies, just driven by a
        // text-scanned "current owner" and a text-scanned recognized-owner
        // set (bare `"label"` entries in `all`) instead of
        // `global_label_scopes`. Already restricted to *labels* only, same
        // as the AST path (`current_global_label_by_text` below has no
        // special case for `MACRO`/`MODULE` names at all).
        //
        // Deliberately plain `parse_document`, not the stale-tolerant
        // `parse_document_for_completion` `all` above already uses: this
        // call's whole purpose is turning the cursor's *line number* into
        // "which scope is it in" (`scope_containing`), and a stale
        // listing's line layout can silently drift from the live text's
        // once lines are inserted/removed above the cursor - a real
        // mis-scoping risk `collect_symbols`'s own plain name list doesn't
        // share (a name is still a name regardless of which line it last
        // appeared to be on).
        let Ok(listing) = self.parse_document(document)
        else {
            let current_owner = current_global_label_by_text(document, line);
            let is_recognized_owner =
                |prefix: &str| all.iter().any(|(n, d)| n == prefix && d == "label");
            return filter_locals_to_owner(
                all.clone(),
                is_recognized_owner,
                current_owner.as_deref()
            );
        };
        let scopes = super::token::global_label_scopes(listing.iter());
        let current_owner = super::token::scope_containing(&scopes, line).map(|(o, _)| o);
        let is_recognized_owner = |prefix: &str| scopes.iter().any(|(o, _)| o == prefix);
        filter_locals_to_owner(all, is_recognized_owner, current_owner.as_deref())
    }

    /// Collect `(source_name, symbol, detail)` for every file this document
    /// `INCLUDE`s/`INCBIN`s/`BINCLUDE`s — on-disk or an embedded
    /// `inner://...` resource — even when never opened by the editor.
    /// `source_name` identifies which included file a symbol came from, for
    /// the completion item's detail text.
    pub(super) fn collect_symbols_from_includes(
        &self,
        document: &Document
    ) -> Vec<(String, String, String)> {
        let text = document.text();
        let mut out = Vec::new();
        for filename in super::definition::extract_include_filenames(&text) {
            let source_name = filename.rsplit('/').next().unwrap_or(&filename).to_string();
            let synthetic_uri = synthetic_include_uri(&filename, &document.uri);
            // `synthetic_uri` is stable per include path, so the version we
            // hand this synthetic `Document` becomes the `parse_cache` key
            // forever (`parse_cache` is keyed by `(uri, version)`). A
            // hardcoded `0` meant the *first* parse of any given included
            // file got cached permanently - later edits to it (in another
            // open buffer, or on disk) never invalidated it for the
            // server's whole lifetime. `inner://` resources are compiled
            // into the binary and genuinely can't change at runtime, so
            // they keep the stable version `0`; everything else uses the
            // same mtime-based `disk_file_version` that `load_document`
            // already relies on for this exact purpose.
            let version = if super::includes::is_inner_uri(&filename) {
                0
            }
            else {
                super::definition::resolve_include_path(&filename, &document.uri)
                    .map(|path| crate::server::backend::disk_file_version(&path))
                    .unwrap_or(0)
            };
            // Cheap freshness check (a `stat()`-backed version, already
            // computed above, against `symbols_cache`'s own in-memory entry)
            // before the expensive part: this used to unconditionally
            // `read_included_file` (a full disk read) and build a fresh
            // `Document` (a new `Rope`) on *every single call* - i.e. every
            // completion request, for every include - before
            // `collect_symbols_cached` ever got a chance to say the cached
            // result was already exact-version-fresh. Most basm sources
            // include a shared routines/constants header, so this fires on
            // essentially every completion in a real project.
            if let Some(entry) = self.symbols_cache.get(&synthetic_uri)
                && entry.0 == version
            {
                for (sym, detail) in entry.1.iter().cloned() {
                    out.push((source_name.clone(), sym, detail));
                }
                continue;
            }
            let Some(content) = super::includes::read_included_file(&filename, &document.uri)
            else {
                continue;
            };
            let included_doc = Document::new(synthetic_uri, content, version);
            // `ExactVersionOnly`, not `ToleratesStale`: unlike the main
            // document or another open tab, nothing re-analyzes this
            // synthetic, disk-read document on its own schedule - the only
            // way it ever gets a fresher parse is a query like this one
            // actually asking for it. Tolerating staleness here would mean
            // an edit to an included file (in another buffer, or on disk)
            // could go unnoticed indefinitely instead of just until the
            // next completion request.
            for (sym, detail) in
                self.collect_symbols_cached(&included_doc, ParseFreshness::ExactVersionOnly)
            {
                out.push((source_name.clone(), sym, detail));
            }
        }
        out
    }
}

/// A collision-free URI for `filename` (an `INCLUDE`/`INCBIN`/`BINCLUDE`
/// target resolved relative to `doc_uri`), for use as a synthetic
/// document's own `parse_cache` key. `Url::parse(&filename)` fails for
/// every ordinary relative include path (it's not an absolute URL) - the
/// previous fallback of reusing `doc_uri` unmodified meant the included
/// file's synthetic document silently got the *including* document's own
/// real URI, so parsing it (`parse_document`, keyed by URI) overwrote the
/// including document's own cached listing on every completion keystroke
/// that touched an include.
pub(super) fn synthetic_include_uri(filename: &str, doc_uri: &Url) -> Url {
    if super::includes::is_inner_uri(filename)
        && let Ok(u) = Url::parse(filename)
    {
        // Already a real, globally unique URI (e.g. `inner://firmware/kernel.asm`).
        return u;
    }
    if let Some(path) = super::definition::resolve_include_path(filename, doc_uri)
        && let Ok(u) = Url::from_file_path(&path)
    {
        return u;
    }
    // Last-resort fallback (e.g. the file doesn't exist on disk yet): never
    // collide with `doc_uri` itself - a distinct fragment keeps this a
    // different cache key even though it isn't a real, resolvable location.
    let mut u = doc_uri.clone();
    u.set_fragment(Some(&format!("include={filename}")));
    u
}

/// Text-based symbol scan used when the document does not parse: labels at
/// line start (with or without `:`), and `name EQU ...` / `name = ...`.
/// Dot-locals are qualified against the last seen global label
/// (`.foo` → `parent.foo`), mirroring `collect_symbols`'s own AST-path
/// convention exactly - `scope_filtered_symbols` relies on this to still be
/// able to scope local-label completion while the document is mid-edit and
/// doesn't parse.
fn collect_symbols_by_text(document: &Document) -> Vec<(String, String)> {
    let text = document.text();
    let mut syms: Vec<(String, String)> = Vec::new();
    // A `Vec` scan per candidate against everything accumulated so far would
    // be O(total-symbols²) - this is the text-scan fallback used whenever
    // the document doesn't parse cleanly (the common state while mid-typing
    // a line), so for the file currently being edited it runs from scratch
    // on many completion keystrokes. A `HashSet` of names seen so far
    // instead, matching the same fix already applied to the sibling
    // `other_documents`/include-merging loop above, makes each candidate an
    // O(1) check.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut current_global: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();

        // RANGE/DEFSECTION start, stop, name — section definition. Checked
        // first and unconditionally (this directive's own line will very
        // often be exactly what fails to parse while it's still being
        // typed, which is precisely when this text-based fallback runs).
        //
        // A directive doesn't necessarily start at column 0: several
        // statements can share one physical line via `:`, and a `/* ... */`
        // block comment can precede it - so every `:`-separated segment is
        // checked, each with a leading block comment stripped first, rather
        // than assuming the keyword starts the (trimmed) line.
        let mut found_range = false;
        for segment in trimmed.split(':') {
            let mut seg = segment.trim_start();
            if let Some(rest) = seg.strip_prefix("/*")
                && let Some(end) = rest.find("*/")
            {
                seg = rest[end + 2..].trim_start();
            }
            let seg_upper = seg.to_uppercase();
            let keyword_len = if seg_upper.starts_with("RANGE ") {
                Some(6)
            }
            else if seg_upper.starts_with("DEFSECTION ") {
                Some(11)
            }
            else {
                None
            };
            let Some(klen) = keyword_len
            else {
                continue;
            };
            found_range = true;
            // RANGE/DEFSECTION are pure ASCII, so `klen` bytes line up the
            // same in `seg` (original case) as in `seg_upper`.
            if let Some(name) = seg[klen..].rsplit(',').next() {
                let name = name.trim();
                if !name.is_empty() && seen.insert(name.to_string()) {
                    syms.push((name.to_string(), "section".to_string()));
                }
            }
        }
        if found_range {
            continue;
        }

        let indent = line.len() - trimmed.len();
        let bytes = trimmed.as_bytes();
        let mut i = 0;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric()
                || bytes[i] == b'_'
                || bytes[i] == b'@'
                || bytes[i] == b'.')
        {
            i += 1;
        }
        if i == 0 || bytes[0].is_ascii_digit() {
            continue;
        }
        let name = &trimmed[..i];
        let rest = trimmed[i..].trim_start();

        let is_label = trimmed[i..].starts_with(':') && !trimmed[i..].starts_with("::")
            || (indent == 0 && (rest.is_empty() || rest.starts_with(';')))
            // `message db "Hello"`: a label with no colon before a statement
            || (indent == 0
                && i < bytes.len()
                && bytes[i].is_ascii_whitespace()
                && !is_mnemonic_or_directive(name)
                && is_mnemonic_or_directive(first_word(rest))
                && !first_word(rest).eq_ignore_ascii_case("equ"));
        let is_equ = rest
            .get(..3)
            .is_some_and(|word| word.eq_ignore_ascii_case("equ"))
            && !rest.as_bytes().get(3).is_some_and(|&b| is_ident_byte(b));
        let is_assign = rest.starts_with('=') && !rest.starts_with("==");

        let detail = if is_label {
            "label"
        }
        else if is_equ || is_assign {
            "constant"
        }
        else {
            continue;
        };
        let display = if is_label && name.starts_with('.') {
            match &current_global {
                Some(g) => format!("{g}{name}"),
                None => name.to_string()
            }
        }
        else {
            if is_label {
                current_global = Some(name.to_string());
            }
            name.to_string()
        };
        if seen.insert(display.clone()) {
            syms.push((display, detail.to_string()));
        }
    }
    syms
}

/// Text-scan equivalent of the AST path's `scope_containing`: the nearest
/// non-local label at or before `line`, using the same label-detection
/// heuristic as `collect_symbols_by_text`. Used only when the document
/// doesn't parse, so `global_label_scopes` can't run.
fn current_global_label_by_text(document: &Document, line: u32) -> Option<String> {
    let text = document.text();
    let mut current: Option<String> = None;
    for (idx, raw_line) in text.lines().enumerate() {
        if idx as u32 > line {
            break;
        }
        let trimmed = raw_line.trim_start();
        let indent = raw_line.len() - trimmed.len();
        let bytes = trimmed.as_bytes();
        let mut i = 0;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'@')
        {
            i += 1;
        }
        if i == 0 {
            continue; // no bare identifier at line start (or it's a dot-local)
        }
        let name = &trimmed[..i];
        let rest = trimmed[i..].trim_start();
        let is_label = trimmed[i..].starts_with(':') && !trimmed[i..].starts_with("::")
            || (indent == 0 && (rest.is_empty() || rest.starts_with(';')));
        if is_label {
            current = Some(name.to_string());
        }
    }
    current
}

/// Shared by `scope_filtered_symbols`'s AST and text-fallback paths: keeps
/// every non-local entry as-is; for a dot-qualified local (`owner.name`),
/// passes it through unfiltered when `owner` isn't recognized at all (see
/// the "known gap" note on `scope_filtered_symbols`), otherwise keeps it
/// (in both bare `.name` and qualified `owner.name` form) only when `owner`
/// matches `current_owner`.
fn filter_locals_to_owner(
    all: Vec<(String, String)>,
    is_recognized_owner: impl Fn(&str) -> bool,
    current_owner: Option<&str>
) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(all.len());
    for (name, detail) in all {
        let Some((prefix, _)) = name.split_once('.')
        else {
            out.push((name, detail));
            continue;
        };
        if !is_recognized_owner(prefix) {
            out.push((name, detail));
            continue;
        }
        if current_owner != Some(prefix) {
            continue; // a different global label's local — out of scope
        }
        let bare = name[prefix.len()..].to_string(); // leading `.` included
        out.push((bare, detail.clone()));
        out.push((name, detail));
    }
    out
}

/// First word of the statement on `line` (label definitions skipped), uppercased.
fn first_statement_word(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric()
            || bytes[i] == b'_'
            || bytes[i] == b'@'
            || bytes[i] == b'.')
    {
        i += 1;
    }
    let stmt = if i > 0 && i < bytes.len() && bytes[i] == b':' {
        trimmed[i + 1..].trim_start()
    }
    else {
        trimmed
    };
    let word: String = stmt
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
        .collect();
    if word.is_empty() {
        None
    }
    else {
        Some(word.to_uppercase())
    }
}

/// A keyword-ish completion (instruction, directive, register…) honouring the
/// case the user started typing.
fn keyword_item(word: &str, detail: &str, case: CasePref) -> CompletionItem {
    let text = apply_case(word, case);
    CompletionItem {
        label: text.clone(),
        kind: Some(CompletionItemKind::KEYWORD),
        detail: Some(detail.to_string()),
        insert_text: Some(text),
        insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
        ..Default::default()
    }
}

/// An operand completion (register / condition / addressing mode).
/// Only the alphabetic part follows the user's case; parentheses and the
/// `+n` displacement placeholder are kept as-is.
fn operand_item(token: &str, detail: &str, case: CasePref) -> CompletionItem {
    let text = match case {
        CasePref::Lower => token.to_lowercase(),
        CasePref::Upper => token.to_string()
    };
    CompletionItem {
        label: text.clone(),
        kind: Some(CompletionItemKind::CONSTANT),
        detail: Some(detail.to_string()),
        insert_text: Some(text),
        insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
        ..Default::default()
    }
}

/// A user-symbol completion — case is preserved verbatim (identifiers are
/// case-sensitive from the user's point of view).
///
/// Carries an explicit `text_edit` replacing `range` (the identifier run
/// already typed before the cursor, from `current_ident_range`) rather than
/// relying on the client's own word-pattern-based replacement range: a bare
/// `.` with nothing typed after it doesn't match
/// `language-configuration-asm.json`'s word pattern
/// (`[.@]?[A-Za-z_][A-Za-z0-9_@.]*` requires a letter/underscore after an
/// optional leading `.`/`@`), so VS Code would otherwise find no replacement
/// range at all and insert without consuming the already-typed `.` —
/// producing `..vsync_loop` when accepting a `.vsync_loop` candidate.
fn symbol_item(sym: &str, detail: &str, range: Range) -> CompletionItem {
    CompletionItem {
        label: sym.to_string(),
        kind: Some(CompletionItemKind::REFERENCE),
        detail: Some(detail.to_string()),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range,
            new_text: sym.to_string()
        })),
        ..Default::default()
    }
}

/// The already-typed identifier run ending at `position` (byte/UTF-16-column
/// treated as equivalent throughout this module, same convention `col`
/// itself already uses) — start of the run `symbol_item`'s `text_edit`
/// should replace. Uses `is_ident_byte` (includes `.`/`@`), so a bare
/// trailing `.` or a partially-typed `owner.local` reference are both
/// covered, not just a plain identifier.
fn current_ident_range(line: &str, position: Position) -> Range {
    let bytes = line.as_bytes();
    let col = (position.character as usize).min(bytes.len());
    let mut start = col;
    while start > 0 && super::token::is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    Range {
        start: Position {
            line: position.line,
            character: start as u32
        },
        end: position
    }
}

/// Filename completions for a file-based directive (INCLUDE, INCBIN, SAVE…).
/// When the cursor is inside a quoted string, complete the path being typed;
/// otherwise offer quoted filenames. Always includes basm's embedded
/// `inner://...` resources alongside on-disk files, since e.g.
/// `INCLUDE "inner://firmware/kernel.asm"` is just as valid a directive
/// argument as a real path.
fn directive_filename_completions(
    document: &Document,
    line: &str,
    line_no: u32,
    col: usize
) -> Vec<CompletionItem> {
    // Detect an open quote before the cursor.
    let before = &line[..byte_offset_for_col(line, col)];
    let in_string = before.matches('"').count() % 2 == 1;
    let prefix = if in_string {
        before.rsplit('"').next().unwrap_or("")
    }
    else {
        ""
    };

    let mut items = on_disk_filename_completions(document, prefix, in_string);
    items.extend(inner_file_completions(prefix, in_string, line_no, col));
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items
}

/// The on-disk half of `directive_filename_completions` — lists entries of
/// the directory implied by `prefix` (everything up to its last `/`),
/// relative to the current document's own directory.
fn on_disk_filename_completions(
    document: &Document,
    prefix: &str,
    in_string: bool
) -> Vec<CompletionItem> {
    let Ok(doc_path) = document.uri.to_file_path()
    else {
        return Vec::new();
    };
    let Some(base_dir) = doc_path.parent()
    else {
        return Vec::new();
    };

    let (dir_part, file_prefix) = match prefix.rfind('/') {
        Some(idx) => (&prefix[..idx], &prefix[idx + 1..]),
        None => ("", prefix)
    };
    let search_dir = if dir_part.is_empty() {
        base_dir.to_path_buf()
    }
    else {
        base_dir.join(dir_part)
    };

    let Ok(entries) = fs_err::read_dir(&search_dir)
    else {
        return Vec::new();
    };

    entries
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(file_prefix) || name.starts_with('.') {
                return None;
            }
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let insert_text = if in_string {
                if is_dir {
                    format!("{name}/")
                }
                else {
                    name.clone()
                }
            }
            else if is_dir {
                format!("\"{name}/")
            }
            else {
                format!("\"{name}\"")
            };
            Some(CompletionItem {
                label: name,
                kind: Some(if is_dir {
                    CompletionItemKind::FOLDER
                }
                else {
                    CompletionItemKind::FILE
                }),
                insert_text: Some(insert_text),
                insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
                ..Default::default()
            })
        })
        .take(200)
        .collect()
}

/// Completions for basm's embedded `inner://...` resource files (crunchers,
/// firmware routines, ...) — the same set `basm --list-embedded` reports.
/// Unlike real directories, `inner://` has no separate "list this
/// subdirectory" step: the whole key is always known ahead of time from the
/// embedded asset table, so — instead of guessing at word-boundary
/// replacement like the on-disk branch does via plain `insert_text` — each
/// candidate carries an explicit `text_edit` that replaces exactly what's
/// been typed inside the quotes with the full key.
fn inner_file_completions(
    prefix: &str,
    in_string: bool,
    line_no: u32,
    col: usize
) -> Vec<CompletionItem> {
    let col = col as u32;
    let prefix_start = if in_string {
        col.saturating_sub(prefix.len() as u32)
    }
    else {
        col
    };

    super::includes::inner_file_names()
        .filter(|key| key.starts_with(prefix))
        .map(|key| {
            let new_text = if in_string {
                key.clone()
            }
            else {
                format!("\"{key}\"")
            };
            CompletionItem {
                label: key,
                kind: Some(CompletionItemKind::FILE),
                detail: Some("Embedded basm resource".to_string()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: Range {
                        start: Position {
                            line: line_no,
                            character: prefix_start
                        },
                        end: Position {
                            line: line_no,
                            character: col
                        }
                    },
                    new_text
                })),
                ..Default::default()
            }
        })
        .collect()
}

/// Completions for SNASET's first argument — the documented flag list
/// (`SNASET_FLAGS`), generated from the `### SNASET` section of
/// `docs/basm/directives.md`. A `NAME:n` entry (e.g. `GA_PAL:n`) is an
/// indexed family: it's inserted as a snippet with the index placeholder
/// selected, ready for the user to type the actual number.
fn snaset_flag_completions() -> Vec<CompletionItem> {
    SNASET_FLAGS
        .iter()
        .map(|(name, desc)| {
            let (insert_text, insert_text_format) = match name.strip_suffix(":n") {
                Some(base) => (format!("{base}:${{1:n}}"), InsertTextFormat::SNIPPET),
                None => (name.to_string(), InsertTextFormat::PLAIN_TEXT)
            };
            CompletionItem {
                label: name.to_string(),
                kind: Some(CompletionItemKind::ENUM_MEMBER),
                detail: Some(desc.to_string()),
                insert_text: Some(insert_text),
                insert_text_format: Some(insert_text_format),
                ..Default::default()
            }
        })
        .collect()
}

#[cfg(test)]
mod form_completion_tests {
    use super::*;

    fn labels(items: &[CompletionItem]) -> Vec<String> {
        items.iter().map(|i| i.label.clone()).collect()
    }

    fn complete(line: &str) -> Vec<CompletionItem> {
        let uri = Url::parse("file:///t.asm").unwrap();
        let doc = crate::common::document::Document::new(uri, format!("{line}\n"), 1);
        AssemblyAnalyzer::new().completion(
            &doc,
            Position {
                line: 0,
                character: line.chars().count() as u32
            }
        )
    }

    #[test]
    fn ld_a_offers_bc_indirect_but_ld_b_does_not() {
        let with_a = labels(&complete("    ld a,"));
        assert!(
            with_a.iter().any(|l| l.eq_ignore_ascii_case("(bc)")),
            "{with_a:?}"
        );
        assert!(with_a.iter().any(|l| l.eq_ignore_ascii_case("i")));

        let with_b = labels(&complete("    ld b,"));
        assert!(
            !with_b.iter().any(|l| l.eq_ignore_ascii_case("(bc)")),
            "{with_b:?}"
        );
        assert!(!with_b.iter().any(|l| l.eq_ignore_ascii_case("i")));
        assert!(with_b.iter().any(|l| l.eq_ignore_ascii_case("a")));
    }

    #[test]
    fn ld_sp_offers_hl_ix_but_no_8bit() {
        let items = labels(&complete("    ld sp,"));
        assert!(
            items.iter().any(|l| l.eq_ignore_ascii_case("hl")),
            "{items:?}"
        );
        assert!(items.iter().any(|l| l.eq_ignore_ascii_case("ix")));
        assert!(!items.iter().any(|l| l.eq_ignore_ascii_case("b")));
    }

    #[test]
    fn case_follows_typed_prefix() {
        // lowercase prefix -> lowercase completions
        let lower = complete("    l");
        let ld_lower = lower
            .iter()
            .find(|i| i.label.eq_ignore_ascii_case("ld"))
            .unwrap();
        assert_eq!(ld_lower.label, "ld");
        // uppercase prefix -> uppercase completions
        let upper = complete("    L");
        let ld_upper = upper
            .iter()
            .find(|i| i.label.eq_ignore_ascii_case("ld"))
            .unwrap();
        assert_eq!(ld_upper.label, "LD");
    }

    #[test]
    fn snippets_are_offered_in_mnemonic_position() {
        let items = complete("    ");
        let snippet = items
            .iter()
            .find(|i| i.kind == Some(CompletionItemKind::SNIPPET) && i.label == "rep");
        assert!(snippet.is_some(), "rep snippet should be offered");
        assert_eq!(
            snippet.unwrap().insert_text_format,
            Some(InsertTextFormat::SNIPPET)
        );
    }

    #[test]
    fn if_endif_snippet_is_offered_in_mnemonic_position() {
        let items = complete("    ");
        let snippet = items
            .iter()
            .find(|i| i.kind == Some(CompletionItemKind::SNIPPET) && i.label == "if");
        assert!(snippet.is_some(), "if snippet should be offered");
        let body = snippet.unwrap().insert_text.as_deref().unwrap_or("");
        assert!(body.contains("endif"), "{body}");
    }

    #[test]
    fn operand_case_follows_typed_prefix() {
        let items = complete("    ld a,b");
        // typed lowercase 'b' -> candidates lowercase
        assert!(items.iter().any(|i| i.label == "c"), "{:?}", labels(&items));
    }

    #[test]
    fn expression_slots_offer_labels() {
        let uri = Url::parse("file:///t2.asm").unwrap();
        let text = "my_routine:\n    ret\n    call ";
        let doc = crate::common::document::Document::new(uri, text.to_string(), 1);
        let items = AssemblyAnalyzer::new().completion(
            &doc,
            Position {
                line: 2,
                character: 9
            }
        );
        assert!(
            items.iter().any(|i| i.label == "my_routine"),
            "labels should be offered for call target: {:?}",
            labels(&items)
        );
    }
}

#[cfg(test)]
mod include_tests {
    use super::*;
    use crate::common::document::Document;

    #[test]
    fn inner_file_completions_matches_the_typed_prefix() {
        let items = inner_file_completions("inner://firm", true, 1, 20);
        assert!(
            items
                .iter()
                .any(|i| i.label == "inner://firmware/kernel.asm"),
            "{items:?}"
        );
        assert!(
            items.iter().all(|i| i.label.starts_with("inner://firm")),
            "{items:?}"
        );

        let item = items
            .iter()
            .find(|i| i.label == "inner://firmware/kernel.asm")
            .unwrap();
        let Some(CompletionTextEdit::Edit(edit)) = &item.text_edit
        else {
            panic!("expected a text edit, got {item:?}");
        };
        assert_eq!(edit.new_text, "inner://firmware/kernel.asm");
        assert_eq!(
            edit.range,
            Range {
                start: Position {
                    line: 1,
                    character: 20 - "inner://firm".len() as u32
                },
                end: Position {
                    line: 1,
                    character: 20
                }
            }
        );
    }

    #[test]
    fn inner_file_completions_outside_a_string_are_quoted() {
        let items = inner_file_completions("", false, 0, 5);
        assert!(!items.is_empty());
        let Some(CompletionTextEdit::Edit(edit)) = &items[0].text_edit
        else {
            panic!("expected a text edit");
        };
        assert!(
            edit.new_text.starts_with('"') && edit.new_text.ends_with('"'),
            "{}",
            edit.new_text
        );
    }

    #[test]
    fn directive_completion_offers_both_disk_and_inner_files() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("helper.asm"), "").unwrap();
        let uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
        let text = "    INCLUDE \"".to_string();
        let doc = Document::new(uri, text.clone(), 1);
        let items = AssemblyAnalyzer::new().completion(
            &doc,
            Position {
                line: 0,
                character: text.len() as u32
            }
        );
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"helper.asm"), "{labels:?}");
        assert!(
            labels.iter().any(|l| l.starts_with("inner://")),
            "{labels:?}"
        );
    }

    #[test]
    fn collect_symbols_from_includes_finds_symbols_in_an_on_disk_include() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("helper.asm"), "HELPER_LABEL:\n    ret\n").unwrap();
        let uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
        let doc = Document::new(uri, "    include \"helper.asm\"\n".to_string(), 1);

        let analyzer = AssemblyAnalyzer::new();
        let syms = analyzer.collect_symbols_from_includes(&doc);
        assert!(
            syms.iter()
                .any(|(src, sym, _)| sym == "HELPER_LABEL" && src == "helper.asm"),
            "{syms:?}"
        );
    }

    /// Regression test: `collect_symbols_from_includes` used to
    /// unconditionally `read_included_file` (a full disk read) before ever
    /// checking whether `symbols_cache` already had this exact version -
    /// i.e. every completion request re-read every included file from disk,
    /// even when nothing about it had changed since the last request.
    #[test]
    fn collect_symbols_from_includes_does_not_reread_an_unchanged_file() {
        use crate::basm::includes::READ_INCLUDED_FILE_CALLS;

        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("helper.asm"), "HELPER_LABEL:\n    ret\n").unwrap();
        let uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
        let doc = Document::new(uri, "    include \"helper.asm\"\n".to_string(), 1);
        let analyzer = AssemblyAnalyzer::new();

        READ_INCLUDED_FILE_CALLS.with(|c| c.set(0));
        let first = analyzer.collect_symbols_from_includes(&doc);
        assert_eq!(READ_INCLUDED_FILE_CALLS.with(|c| c.get()), 1);

        let second = analyzer.collect_symbols_from_includes(&doc);
        assert_eq!(
            READ_INCLUDED_FILE_CALLS.with(|c| c.get()),
            1,
            "a second call with the include file unchanged on disk must hit \
             symbols_cache, not read it again"
        );
        assert_eq!(first, second);
    }

    /// Regression test for the hardcoded-version-0 stale-cache bug: since
    /// `synthetic_include_uri` is stable per include path, giving every
    /// included file's synthetic `Document` version `0` meant the *first*
    /// parse of a given included file got cached forever in
    /// `parse_cache` (keyed by `(uri, version)`) - later edits to that
    /// file on disk were never picked up, for the server's whole
    /// lifetime. Version must now track the included file's on-disk
    /// mtime (`disk_file_version`), the same way `load_document` already
    /// does for opened documents.
    #[test]
    fn collect_symbols_from_includes_picks_up_edits_to_the_included_file() {
        let tmp = camino_tempfile::tempdir().unwrap();
        let helper_path = tmp.path().join("helper.asm");
        std::fs::write(&helper_path, "OLD_LABEL:\n    ret\n").unwrap();
        let uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
        let doc = Document::new(uri, "    include \"helper.asm\"\n".to_string(), 1);

        let analyzer = AssemblyAnalyzer::new();
        let before = analyzer.collect_symbols_from_includes(&doc);
        assert!(
            before.iter().any(|(_, sym, _)| sym == "OLD_LABEL"),
            "{before:?}"
        );

        // Simulate an on-disk edit to the included file, made in another
        // buffer (so the *including* document's own version never
        // changes) - bump mtime forward so `disk_file_version` sees it as
        // a distinct version, exactly like the sibling
        // `disk_file_version_tests` do.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::write(&helper_path, "NEW_LABEL:\n    ret\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&helper_path)
            .unwrap()
            .set_modified(later)
            .unwrap();

        let after = analyzer.collect_symbols_from_includes(&doc);
        assert!(
            after.iter().any(|(_, sym, _)| sym == "NEW_LABEL"),
            "stale cache: {after:?}"
        );
        assert!(
            !after.iter().any(|(_, sym, _)| sym == "OLD_LABEL"),
            "stale cache still serving the old symbol: {after:?}"
        );
    }

    /// Regression test for the synthetic include-doc URI collision bug:
    /// `collect_symbols_from_includes` used to give the included file's
    /// throwaway `Document` the *parent's own URI* (since `Url::parse` on
    /// an ordinary relative path fails), so parsing it overwrote the
    /// parent's real `parse_cache` entry on every call.
    #[test]
    fn collect_symbols_from_includes_does_not_clobber_the_parent_s_own_parse_cache() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("helper.asm"), "HELPER_LABEL:\n    ret\n").unwrap();
        let uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
        let doc = Document::new(uri, "    include \"helper.asm\"\n".to_string(), 1);

        let analyzer = AssemblyAnalyzer::new();
        let before = analyzer
            .parse_document(&doc)
            .expect("parent document should parse cleanly");

        analyzer.collect_symbols_from_includes(&doc);

        let after = analyzer
            .parse_document(&doc)
            .expect("parent document should still parse cleanly");
        assert!(
            std::sync::Arc::ptr_eq(&before, &after),
            "collect_symbols_from_includes must not evict the parent's own cache entry"
        );
    }

    #[test]
    fn collect_symbols_from_includes_finds_symbols_in_an_inner_file() {
        let uri = Url::parse("file:///main.asm").unwrap();
        let doc = Document::new(uri, "    include \"inner://crtc.asm\"\n".to_string(), 1);

        let analyzer = AssemblyAnalyzer::new();
        let syms = analyzer.collect_symbols_from_includes(&doc);
        assert!(
            syms.iter()
                .any(|(src, sym, _)| sym == "CRTC_REG_COUNTER" && src == "crtc.asm"),
            "{syms:?}"
        );
    }

    #[test]
    fn included_symbols_are_offered_in_completion() {
        let tmp = camino_tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("helper.asm"), "HELPER_LABEL:\n    ret\n").unwrap();
        let uri = Url::from_file_path(tmp.path().join("main.asm")).unwrap();
        let text = "    include \"helper.asm\"\n    call ".to_string();
        let doc = Document::new(uri, text.clone(), 1);
        let items = AssemblyAnalyzer::new().completion(
            &doc,
            Position {
                line: 1,
                character: 9
            }
        );
        assert!(
            items.iter().any(|i| i.label == "HELPER_LABEL"),
            "{:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }

    /// Regression test for symbols wrapped in an `ifndef GUARD ... endif`
    /// header guard not being offered — `listing.iter()` alone only sees
    /// top-level statements, and a fully-guarded file has exactly one
    /// top-level token (the `IF`), hiding everything inside it. This is
    /// extremely common in real-world sources (see the next test, against
    /// the actual `inner://ga.asm` embedded resource).
    #[test]
    fn symbols_wrapped_in_an_ifndef_guard_are_still_found() {
        let uri = Url::parse("file:///guarded.asm").unwrap();
        let text = "    ifndef GUARD\nGUARDED_LABEL:\n    ret\nGUARDED_CONST set 1\n    endif\n";
        let doc = Document::new(uri, text.to_string(), 1);

        let syms = AssemblyAnalyzer::new().collect_symbols(&doc, ParseFreshness::ExactVersionOnly);
        let names: Vec<&str> = syms.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"GUARDED_LABEL"), "{names:?}");
        assert!(names.contains(&"GUARDED_CONST"), "{names:?}");
    }

    /// Same bug, against the real embedded resource that surfaced it:
    /// `inner://ga.asm`'s entire content (including `GA_BLACK`, defined via
    /// `GA_BLACK set GA_COL_00`) is wrapped in a single `ifndef GA_COL_00
    /// ... endif`.
    #[test]
    fn ga_asm_color_constants_are_found_through_its_ifndef_guard() {
        let uri = Url::parse("file:///main.asm").unwrap();
        let doc = Document::new(uri, "    include \"inner://ga.asm\"\n".to_string(), 1);

        let analyzer = AssemblyAnalyzer::new();
        let syms = analyzer.collect_symbols_from_includes(&doc);
        let names: Vec<&str> = syms.iter().map(|(_, sym, _)| sym.as_str()).collect();
        assert!(names.contains(&"GA_COL_00"), "{names:?}");
        assert!(names.contains(&"GA_BLACK"), "{names:?}");
    }
}

#[cfg(test)]
mod snaset_and_section_tests {
    use super::*;
    use crate::common::document::Document;

    fn complete(text: &str, line: u32, character: u32) -> Vec<CompletionItem> {
        let uri = Url::parse("file:///t.asm").unwrap();
        let doc = Document::new(uri, text.to_string(), 1);
        AssemblyAnalyzer::new().completion(&doc, Position { line, character })
    }

    fn labels(items: &[CompletionItem]) -> Vec<String> {
        items.iter().map(|i| i.label.clone()).collect()
    }

    #[test]
    fn snaset_first_argument_offers_only_documented_flags() {
        let text = "SNASET ";
        let items = complete(text, 0, text.len() as u32);
        let ls = labels(&items);
        assert!(ls.contains(&"Z80_AF".to_string()), "{ls:?}");
        assert!(ls.contains(&"GA_PAL:n".to_string()), "{ls:?}");
        assert_eq!(items.len(), SNASET_FLAGS.len(), "{ls:?}");
    }

    #[test]
    fn snaset_second_argument_is_not_restricted_to_the_flag_list() {
        let text = "MY_LABEL:\n    ret\nSNASET Z80_AF, ";
        let last_line_len = text.lines().last().unwrap().len() as u32;
        let items = complete(text, 2, last_line_len);
        let ls = labels(&items);
        assert!(
            ls.contains(&"MY_LABEL".to_string()),
            "second argument should fall back to ordinary symbols: {ls:?}"
        );
        assert_ne!(
            items.len(),
            SNASET_FLAGS.len(),
            "must not be exclusively the flag list here: {ls:?}"
        );
    }

    #[test]
    fn indexed_snaset_flag_completes_as_a_snippet() {
        let text = "SNASET ";
        let items = complete(text, 0, text.len() as u32);
        let item = items
            .iter()
            .find(|i| i.label == "GA_PAL:n")
            .expect("GA_PAL:n offered");
        assert_eq!(item.insert_text_format, Some(InsertTextFormat::SNIPPET));
        assert_eq!(item.insert_text.as_deref(), Some("GA_PAL:${1:n}"));
    }

    #[test]
    fn plain_snaset_flag_inserts_as_is() {
        let text = "SNASET ";
        let items = complete(text, 0, text.len() as u32);
        let item = items
            .iter()
            .find(|i| i.label == "Z80_AF")
            .expect("Z80_AF offered");
        assert_eq!(item.insert_text_format, Some(InsertTextFormat::PLAIN_TEXT));
        assert_eq!(item.insert_text.as_deref(), Some("Z80_AF"));
    }

    #[test]
    fn range_defined_section_name_is_offered_in_completion() {
        let text = "RANGE 0x4000, 0x8000, MY_SECTION\nSECTION ";
        let last_line_len = text.lines().last().unwrap().len() as u32;
        let items = complete(text, 1, last_line_len);
        assert!(
            labels(&items).contains(&"MY_SECTION".to_string()),
            "{:?}",
            labels(&items)
        );
    }

    /// The text-based fallback (used when the document doesn't fully parse,
    /// e.g. while another line is still being typed) must not assume RANGE/
    /// DEFSECTION starts at column 0 either — same reasoning as the AST path
    /// tested in `symbols.rs`'s `multi_statement_line_tests`.
    #[test]
    fn text_fallback_finds_range_after_a_colon_separated_statement() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "    LD A,1 : RANGE 0x4000, 0x8000, MY_SECTION\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let syms = collect_symbols_by_text(&doc);
        assert!(syms.iter().any(|(n, _)| n == "MY_SECTION"), "{syms:?}");
    }

    #[test]
    fn text_fallback_finds_a_label_with_no_colon_before_a_statement() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "message db 1\nsize equ 2\nld a,1\n indented db 1\na_macro b\nx\u{e9} \u{e9}\u{e9}\n\tld a,\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let syms = collect_symbols_by_text(&doc);
        assert_eq!(
            syms,
            [("message", "label"), ("size", "constant")]
                .map(|(n, d)| (n.to_string(), d.to_string()))
        );
    }

    #[test]
    fn text_fallback_finds_range_after_a_block_comment() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "/* comment */ RANGE 0x4000, 0x8000, OTHER_SECTION\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let syms = collect_symbols_by_text(&doc);
        assert!(syms.iter().any(|(n, _)| n == "OTHER_SECTION"), "{syms:?}");
    }
}

#[cfg(test)]
mod directive_detail_and_symbol_parity_tests {
    use super::*;
    use crate::common::document::Document;

    #[test]
    fn directive_completions_carry_a_one_line_detail_from_the_docs() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let doc = Document::new(uri, String::new(), 1);
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 0,
                character: 0
            },
            &[]
        );
        let org = items.iter().find(|i| i.label == "ORG").unwrap();
        assert_eq!(
            org.detail.as_deref(),
            Some("Set the assembly address. Code will be placed at this address in memory.")
        );
    }

    #[test]
    fn module_names_are_offered_in_completion_matching_the_outline() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "MODULE foo\nENDMODULE\n\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 2,
                character: 0
            },
            &[]
        );
        assert!(
            items
                .iter()
                .any(|i| i.label == "foo" && i.detail.as_deref() == Some("module")),
            "{items:?}"
        );
    }

    #[test]
    fn function_names_are_offered_in_completion() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "FUNCTION double(x)\n  RETURN x*2\nENDFUNCTION\n\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 3,
                character: 0
            },
            &[]
        );
        assert!(
            items
                .iter()
                .any(|i| i.label == "double" && i.detail.as_deref() == Some("function")),
            "{items:?}"
        );
    }

    #[test]
    fn local_labels_are_qualified_with_their_parent_global_label() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "global_label\n.local\n\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 2,
                character: 0
            },
            &[]
        );
        assert!(
            items.iter().any(|i| i.label == "global_label.local"),
            "{items:?}"
        );
    }

    #[test]
    fn local_labels_offer_bare_and_qualified_forms_within_their_scope_only() {
        let uri = Url::parse("file:///t.asm").unwrap();
        // Cursor sits right after the `.` of a real, already-parseable
        // instruction operand (`jp .g1l1`, mid-token) - unlike a
        // syntactically-invalid lone `.` on its own line, this keeps the
        // whole document parsing cleanly, so real scope computation runs
        // instead of falling back to the unqualified text-scan path.
        let line3 = "    jp .g1l1";
        let text = format!("g1\n.g1l1\n.g1l2\n{line3}\ng2\n.g2l1\n.g2l2\n");
        let doc = Document::new(uri, text, 1);
        let col = line3.find('.').unwrap() as u32 + 1;
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 3,
                character: col
            },
            &[]
        );
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();

        for expected in [".g1l1", ".g1l2", "g1.g1l1", "g1.g1l2", "g1", "g2"] {
            assert!(
                labels.contains(&expected),
                "expected {expected:?} in {labels:?}"
            );
        }
        for unexpected in [".g2l1", ".g2l2", "g2.g2l1", "g2.g2l2"] {
            assert!(
                !labels.contains(&unexpected),
                "did not expect {unexpected:?} in {labels:?}"
            );
        }
    }

    /// Regression test for a user report: `jr nc, .` (a bare trailing `.`
    /// with nothing after it) doesn't parse as a complete operand, so the
    /// whole document fails to parse while it's being typed - this used to
    /// make `scope_filtered_symbols` fall back to *every* symbol in the
    /// document, unfiltered, offering locals from unrelated scopes. The
    /// text-based fallback (`collect_symbols_by_text` +
    /// `current_global_label_by_text`) must still scope correctly.
    #[test]
    fn local_label_completion_is_scoped_even_when_the_current_line_fails_to_parse() {
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "demo_run\n    ld b, 0xf5\n.vsync_loop\n    in a, (c)\n    rra\n    jr nc, .\n\
                     other_routine\n.other_loop\n    ret\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let last_line = "    jr nc, .";
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 5,
                character: last_line.len() as u32
            },
            &[]
        );
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();

        assert!(labels.contains(&".vsync_loop"), "{labels:?}");
        assert!(labels.contains(&"demo_run.vsync_loop"), "{labels:?}");
        assert!(
            !labels.contains(&".other_loop"),
            "a different global's local must not be offered: {labels:?}"
        );
        assert!(!labels.contains(&"other_routine.other_loop"), "{labels:?}");

        // The duplicated-dot bug: accepting `.vsync_loop` must replace the
        // already-typed `.`, not insert alongside it.
        let item = items
            .iter()
            .find(|i| i.label == ".vsync_loop")
            .expect("expected .vsync_loop to be offered");
        let Some(CompletionTextEdit::Edit(edit)) = &item.text_edit
        else {
            panic!("expected a text_edit, got {:?}", item.text_edit);
        };
        assert_eq!(edit.new_text, ".vsync_loop");
        let dot_col = last_line.rfind('.').unwrap() as u32;
        assert_eq!(edit.range.start.character, dot_col, "{edit:?}");
        assert_eq!(edit.range.end.character, last_line.len() as u32, "{edit:?}");
    }

    #[test]
    fn bare_word_completion_offers_qualified_locals_from_every_scope_not_just_the_current_one() {
        // Regression test for a user report: completing a *bare* (non-dotted)
        // reference must not be scope-filtered at all - `.g1l1`/`.g1l2`
        // belong to `global1`, but the cursor sits inside `global2`'s scope
        // on the last line, and no `.` has been typed. Every local label,
        // from every scope, must still be offered (in its qualified form).
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "global1\n.g1l1\n.g1l2\nglobal2\n.g2l1\n.g2l2\n\nld hl, gl\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let last_line_text = "ld hl, gl";
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 7,
                character: last_line_text.len() as u32
            },
            &[]
        );
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();

        for expected in [
            "global1.g1l1",
            "global1.g1l2",
            "global2.g2l1",
            "global2.g2l2"
        ] {
            assert!(
                labels.contains(&expected),
                "expected {expected:?} in {labels:?}"
            );
        }
        // Bare (unqualified) local forms are never offered outside a dotted
        // context - they'd never even match the (non-dotted) text typed.
        for unexpected in [".g1l1", ".g1l2", ".g2l1", ".g2l2"] {
            assert!(
                !labels.contains(&unexpected),
                "did not expect {unexpected:?} in {labels:?}"
            );
        }
    }

    #[test]
    fn dotted_completion_after_a_comma_scopes_to_the_enclosing_global_label() {
        // Regression test matching a user report: `ld hl, .g` (cursor right
        // after the `.`) inside `global2`'s scope must offer `.g2l1`/
        // `.g2l2` (bare, in-scope) and `global2.g2l1`/`global2.g2l2`
        // (qualified), but never `global1`'s locals.
        let uri = Url::parse("file:///t.asm").unwrap();
        let text = "global1\n.g1l1\n.g1l2\nglobal2\n.g2l1\n.g2l2\n\nld hl, .g\n";
        let doc = Document::new(uri, text.to_string(), 1);
        let last_line_text = "ld hl, .g";
        let items = AssemblyAnalyzer::new().completion_with_documents(
            &doc,
            Position {
                line: 7,
                character: last_line_text.len() as u32
            },
            &[]
        );
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();

        for expected in [".g2l1", ".g2l2", "global2.g2l1", "global2.g2l2"] {
            assert!(
                labels.contains(&expected),
                "expected {expected:?} in {labels:?}"
            );
        }
        for unexpected in [".g1l1", ".g1l2", "global1.g1l1", "global1.g1l2"] {
            assert!(
                !labels.contains(&unexpected),
                "did not expect {unexpected:?} in {labels:?}"
            );
        }
    }
}

#[cfg(test)]
mod symbols_cache_tests {
    use super::*;

    fn doc(text: &str, version: i32) -> Document {
        Document::new(
            Url::parse("file:///t.asm").unwrap(),
            text.to_string(),
            version
        )
    }

    #[test]
    fn same_version_reuses_the_cached_symbols_without_recomputing() {
        let analyzer = AssemblyAnalyzer::new();
        let d = doc("label1\n", 1);

        let _ = analyzer.collect_symbols_cached(&d, ParseFreshness::ExactVersionOnly);
        let first = analyzer.symbols_cache.get(&d.uri).unwrap().1.clone();

        let _ = analyzer.collect_symbols_cached(&d, ParseFreshness::ExactVersionOnly);
        let second = analyzer.symbols_cache.get(&d.uri).unwrap().1.clone();

        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn exact_version_only_a_version_bump_recomputes_the_cached_symbols() {
        let analyzer = AssemblyAnalyzer::new();
        let d1 = doc("label1\n", 1);
        let _ = analyzer.collect_symbols_cached(&d1, ParseFreshness::ExactVersionOnly);
        let first = analyzer.symbols_cache.get(&d1.uri).unwrap().1.clone();

        let d2 = doc("label2\n", 2);
        let _ = analyzer.collect_symbols_cached(&d2, ParseFreshness::ExactVersionOnly);
        let second = analyzer.symbols_cache.get(&d2.uri).unwrap().1.clone();

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(second[0].0, "label2");
    }

    #[test]
    fn tolerates_stale_serves_whatever_is_cached_until_a_real_reparse_happens() {
        // The whole point of `ToleratesStale`: avoid a full re-parse on
        // every keystroke by reusing whatever's already parsed, even from
        // an older version - so a version bump *alone*, with no real parse
        // in between, must not immediately see new content.
        let analyzer = AssemblyAnalyzer::new();
        let d1 = doc("label1\n", 1);
        let _ = analyzer.collect_symbols_cached(&d1, ParseFreshness::ToleratesStale);

        let d2 = doc("label2\n", 2);
        let stale = analyzer.collect_symbols_cached(&d2, ParseFreshness::ToleratesStale);
        assert_eq!(
            stale[0].0, "label1",
            "expected the stale cached parse to still be served: {stale:?}"
        );

        // Once something actually reparses at a newer version - exactly
        // what `spawn_deferred_analysis`'s debounced pass does in real
        // usage, ~250ms after typing pauses - a *later* version's request
        // picks up that fresher content. (Not the *same* version `stale`
        // was served at: `symbols_cache` itself is still exact-version-keyed
        // and won't re-check parse_cache for a version it already answered,
        // so convergence happens on the next version change, not
        // retroactively - a real, narrow, and short-lived limitation, since
        // in practice a version is superseded by the next keystroke almost
        // immediately anyway.)
        let _ = analyzer.parse_document(&d2);
        let d3 = doc("label2\n", 3);
        let fresh = analyzer.collect_symbols_cached(&d3, ParseFreshness::ToleratesStale);
        assert_eq!(fresh[0].0, "label2", "{fresh:?}");
    }

    #[test]
    fn evict_clears_the_cached_symbols() {
        let analyzer = AssemblyAnalyzer::new();
        let d = doc("label1\n", 1);
        let _ = analyzer.collect_symbols_cached(&d, ParseFreshness::ExactVersionOnly);
        assert_eq!(analyzer.symbols_cache.len(), 1);

        analyzer.evict(&d.uri);
        assert_eq!(analyzer.symbols_cache.len(), 0);
    }

    /// Regression test for the lazy-gating rewrite of
    /// `completion_with_documents`: a completion context that cannot use
    /// symbols at all (`SNASET`'s flag-name argument) must not include any
    /// cross-document symbol in its results, while a context that does
    /// accept expressions must still see them - confirming the closure is
    /// invoked exactly where (and only where) the eager code used to run.
    #[test]
    fn snaset_flag_context_does_not_offer_symbols_but_an_expression_slot_still_does() {
        let text = "SNASET \nglobal_label\n ld a, ";
        let other = Document::new(
            Url::parse("file:///other.asm").unwrap(),
            "other_label\n".to_string(),
            1
        );
        let analyzer = AssemblyAnalyzer::new();

        let d = doc(text, 1);
        let snaset_items = analyzer.completion_with_documents(
            &d,
            Position {
                line: 0,
                character: 7
            },
            &[other.clone()]
        );
        assert!(
            !snaset_items
                .iter()
                .any(|i| i.label == "global_label" || i.label == "other_label"),
            "{snaset_items:?}"
        );

        let operand_items = analyzer.completion_with_documents(
            &d,
            Position {
                line: 2,
                character: 6
            },
            &[other]
        );
        assert!(
            operand_items.iter().any(|i| i.label == "global_label"),
            "{operand_items:?}"
        );
        assert!(
            operand_items.iter().any(|i| i.label == "other_label"),
            "{operand_items:?}"
        );
    }
}

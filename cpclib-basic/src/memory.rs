//! A Locomotive BASIC program and its interpreter's state in a CPC's memory: what a debugger
//! (an emulator, a DAP server, a snapshot viewer) reads there.
//!
//! * the program as the interpreter runs it, hidden lines included ([`program_lines`]);
//! * the variables, `DEF FN`s and arrays ([`variables`], [`arrays`]);
//! * the `GOSUB` / `FOR` / `WHILE` stack ([`execution_stack`]);
//! * where the interpreter keeps all this ([`Workspace`]), for BASIC 1.0 (464) and 1.1
//!   (664, 6128, Plus).
//!
//! The memory is read through [`BasicMemory`] (a closure `Fn(u16) -> u8` is one), the base
//! 64K (the program at `&0170` sits under the lower ROM).
//!
//! The layout follows Bread80's unassembly of BASIC 1.1 and its memory map, which also gives
//! the 464's addresses (<https://github.com/Bread80/Amstrad-CPC-BASIC-Source>,
//! `Includes/MemoryBASIC.txt`, `VariableArrayFN.asm`).

use std::collections::{HashMap, HashSet};

use crate::binary_parser;
use crate::tokens::{BasicFloat, BasicToken, BasicTokenNoPrefix, BasicValue};

/// What a CPC's memory is to the readers of this module: a byte at an address of the base
/// 64K.
pub trait BasicMemory {
    fn peek(&self, address: u16) -> u8;

    /// A little-endian word.
    fn deek(&self, address: u16) -> u16 {
        u16::from_le_bytes([self.peek(address), self.peek(address.wrapping_add(1))])
    }
}

impl<F: Fn(u16) -> u8> BasicMemory for F {
    fn peek(&self, address: u16) -> u8 {
        self(address)
    }
}

/// A whole 64K (a snapshot's base RAM, say).
impl BasicMemory for [u8] {
    fn peek(&self, address: u16) -> u8 {
        self.get(address as usize).copied().unwrap_or(0)
    }
}

/// The two versions of Locomotive BASIC: their workspaces differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BasicVersion {
    /// BASIC 1.0, of the 464.
    V10,
    /// BASIC 1.1, of the 664, 6128 and the Plus machines.
    V11
}

impl BasicVersion {
    /// 10 or 11.
    pub fn number(self) -> u8 {
        match self {
            Self::V10 => 10,
            Self::V11 => 11
        }
    }

    pub fn workspace(self) -> &'static Workspace {
        match self {
            Self::V10 => &Workspace::BASIC_10,
            Self::V11 => &Workspace::BASIC_11
        }
    }
}

/// Where a BASIC keeps its buffers, pointers and lists (Bread80's `MemoryBASIC.txt`; 1.0's
/// addresses are not all 1.1's plus `&19`, each one is listed).
#[derive(Debug, PartialEq, Eq)]
pub struct Workspace {
    /// The line input buffer (256 bytes): a line as typed, `INPUT`'s answer.
    pub input_buffer: u16,
    /// `ERR`: the number of the last error.
    pub err: u16,
    /// The line of the last error.
    pub error_line: u16,
    /// The line of `ON ERROR GOTO` (its address; 0 if none).
    pub on_error: u16,
    /// The chain heads of the scalar variables, `A` to `Z` (26 words).
    pub variable_heads: u16,
    /// The chain head of the `DEF FN`s (right after the variables' heads).
    pub def_fn_head: u16,
    /// The chain heads of the real, integer and string arrays.
    pub real_array_head: u16,
    pub int_array_head: u16,
    pub string_array_head: u16,
    /// `DEFINT` / `DEFSTR` / `DEFREAL` of `A` to `Z` (26 bytes: 2, 3 or 5).
    pub default_types: u16,
    /// `READ`'s pointer: the byte before the next `DATA` item.
    pub read_pointer: u16,
    /// The byte before the statement run (`&003F`, or 0, in direct mode).
    pub current_statement: u16,
    /// The line-number field of the line run (0 in direct mode).
    pub current_line: u16,
    /// `TRON`.
    pub trace: u16,
    /// The program is protected.
    pub protection: u16,
    /// `HIMEM`.
    pub himem: u16,
    /// The byte before the program.
    pub end_of_reserved_area: u16,
    /// The byte after the program; the variables and `DEF FN`s; the arrays; the free space.
    pub program_end: u16,
    pub variables_start: u16,
    pub arrays_start: u16,
    pub arrays_end: u16,
    /// The `GOSUB` / `FOR` / `WHILE` stack: its first byte, its last, the next free one.
    pub stack_start: u16,
    pub stack_last: u16,
    pub stack_pointer: u16,
    /// The end of the free space (the byte before the strings) and of the strings.
    pub free_end: u16,
    pub strings_end: u16,
    /// The file buffer: flags (`&04` allocated) and its address (4K).
    pub file_buffer_flags: u16,
    pub file_buffer: u16
}

impl Workspace {
    pub const BASIC_10: Workspace = Workspace {
        input_buffer: 0xACA4,
        err: 0xADAA,
        error_line: 0xADAD,
        on_error: 0xADAF,
        variable_heads: 0xADD0,
        def_fn_head: 0xAE04,
        real_array_head: 0xAE06,
        int_array_head: 0xAE08,
        string_array_head: 0xAE0A,
        default_types: 0xAE0C,
        read_pointer: 0xAE30,
        current_statement: 0xAE34,
        current_line: 0xAE36,
        trace: 0xAE38,
        protection: 0xAE45,
        himem: 0xAE7B,
        end_of_reserved_area: 0xAE81,
        program_end: 0xAE83,
        variables_start: 0xAE85,
        arrays_start: 0xAE87,
        arrays_end: 0xAE89,
        stack_start: 0xAE8C,
        stack_last: 0xB08A,
        stack_pointer: 0xB08B,
        free_end: 0xB08D,
        strings_end: 0xB08F,
        file_buffer_flags: 0xB091,
        file_buffer: 0xB094
    };
    pub const BASIC_11: Workspace = Workspace {
        input_buffer: 0xAC8A,
        err: 0xAD90,
        error_line: 0xAD94,
        on_error: 0xAD96,
        variable_heads: 0xADB7,
        def_fn_head: 0xADEB,
        real_array_head: 0xADED,
        int_array_head: 0xADEF,
        string_array_head: 0xADF1,
        default_types: 0xADF3,
        read_pointer: 0xAE17,
        current_statement: 0xAE1B,
        current_line: 0xAE1D,
        trace: 0xAE1F,
        protection: 0xAE2C,
        himem: 0xAE5E,
        end_of_reserved_area: 0xAE64,
        program_end: 0xAE66,
        variables_start: 0xAE68,
        arrays_start: 0xAE6A,
        arrays_end: 0xAE6C,
        stack_start: 0xAE70,
        stack_last: 0xB06E,
        stack_pointer: 0xB06F,
        free_end: 0xB071,
        strings_end: 0xB073,
        file_buffer_flags: 0xB075,
        file_buffer: 0xB076
    };
}

// ------------------------------------------------------------------ the program

/// Where the program and its variables are, what is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramState {
    pub prog_start: u16,
    /// The byte after the program (its end marker included).
    pub txttop: u16,
    pub variables: u16,
    /// The arrays, after the variables.
    pub vartop: u16,
    /// The free space, after the arrays.
    pub arrend: u16,
    /// The line run; `None` in direct mode.
    pub line: Option<u16>,
    /// The byte before the statement run (a [`MemoryStatement::addr`]).
    pub stmt_addr: u16,
    /// Whether it is the first statement of its line.
    pub first_statement: bool
}

impl ProgramState {
    pub fn read(memory: &(impl BasicMemory + ?Sized), version: BasicVersion) -> Self {
        let ws = version.workspace();
        let line_field = memory.deek(ws.current_line);
        let stmt_addr = memory.deek(ws.current_statement);
        let line = (line_field != 0).then(|| memory.deek(line_field));
        Self {
            prog_start: memory.deek(ws.end_of_reserved_area).wrapping_add(1),
            txttop: memory.deek(ws.program_end),
            variables: memory.deek(ws.variables_start),
            vartop: memory.deek(ws.arrays_start),
            arrend: memory.deek(ws.arrays_end),
            line,
            stmt_addr,
            // the first statement follows the line number's high byte
            first_statement: line.is_some() && stmt_addr == line_field.wrapping_add(1)
        }
    }

    /// The program's bytes, its end marker included.
    pub fn program_bytes(&self, memory: &(impl BasicMemory + ?Sized)) -> Vec<u8> {
        (self.prog_start..self.txttop.max(self.prog_start))
            .map(|a| memory.peek(a))
            .collect()
    }
}

/// Why `LIST` skips a line the interpreter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hidden {
    /// An earlier line's length field was enlarged to cover it ([`BasicProgram::hide_line`]):
    /// `LIST`, and `GOTO`'s search, jump over it by the lengths; the interpreter runs the
    /// line after a `0`, whatever the length said.
    ///
    /// [`BasicProgram::hide_line`]: crate::BasicProgram::hide_line
    Length,
    /// Its number is 0: `LIST` starts at 1.
    LineZero
}

/// A line of a program in memory.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryLine {
    /// Its length field.
    pub addr: u16,
    pub number: u16,
    /// Its bytes as the interpreter runs them, up to its `0` (its length field may say more).
    pub length: u16,
    /// Its tokens (a `GOTO` target the ROM turned into an address back to its number).
    pub tokens: Vec<BasicToken>,
    pub statements: Vec<MemoryStatement>,
    /// Why `LIST` skips it; `None` for a listed line.
    pub hidden: Option<Hidden>
}

/// A statement of a [`MemoryLine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStatement {
    /// What [`Workspace::current_statement`] holds while it runs: the byte before it (the
    /// line number's high byte, or the `:` before it).
    pub addr: u16,
    /// The `:` or end of line after it (exclusive end).
    pub end: u16,
    /// Preceded by a `:`.
    pub colon: bool,
    pub text: String,
    /// The variables it names, as written (`A%`, `MSG$`).
    pub vars: Vec<String>
}

/// The candidate ends tried for a line, a line with more `0` bytes in its constants being
/// unlikely.
const ENDS_TRIED: usize = 64;

/// The line at `offset`, ended by the first `0` that ends its tokens (a `0` byte may be part
/// of a constant): its number, tokens and length.
fn line_at(bytes: &[u8], offset: usize) -> Option<(u16, Vec<BasicToken>, usize)> {
    let header = bytes.get(offset..offset + 4)?;
    let number = u16::from_le_bytes([header[2], header[3]]);
    let ends = (offset + 4..bytes.len())
        .filter(|&i| bytes[i] == 0)
        .take(ENDS_TRIED);
    for end in ends {
        let length = end + 1 - offset;
        let Ok(length_field) = u16::try_from(length)
        else {
            break;
        };
        let mut line = Vec::with_capacity(length);
        line.extend_from_slice(&length_field.to_le_bytes());
        line.extend_from_slice(&bytes[offset + 2..=end]);
        let mut input = line.as_slice();
        if let Ok(Some(decoded)) = binary_parser::line_or_end(&mut input) {
            let ended = decoded.tokens().last()
                == Some(&BasicToken::SimpleToken(
                    BasicTokenNoPrefix::EndOfTokenisedLine
                ));
            if input.is_empty() && ended {
                return Some((number, decoded.tokens().to_vec(), length));
            }
        }
    }
    None
}

/// The program `bytes` (at `base`, its end marker included) as the interpreter runs it: each
/// line after the `0` of the one before, the hidden ones included (see [`Hidden`]), split in
/// statements.
pub fn program_lines(bytes: &[u8], base: u16) -> Result<Vec<MemoryLine>, String> {
    // what LIST follows: the length fields
    let mut listed = HashSet::new();
    let mut offset = 0usize;
    while let Some(field) = bytes.get(offset..offset + 2) {
        let length = u16::from_le_bytes([field[0], field[1]]) as usize;
        if length == 0 || !listed.insert(offset) {
            break;
        }
        offset += length;
    }
    // what RUN runs: line after line
    let mut lines: Vec<(usize, u16, Vec<BasicToken>, usize)> = Vec::new();
    let mut offset = 0usize;
    loop {
        match bytes.get(offset..offset + 2) {
            Some([0, 0]) => break,
            Some(_) => {},
            None if bytes.is_empty() => break,
            None => {
                return Err(format!(
                    "the program has no end after &{:04X}",
                    base as usize + offset
                ));
            }
        }
        let (number, tokens, length) = line_at(bytes, offset).ok_or_else(|| {
            format!("cannot decode the line at &{:04X}", base as usize + offset)
        })?;
        lines.push((offset, number, tokens, length));
        offset += length;
    }
    // GOTO's targets the ROM turned into addresses (the byte before the line): numbers again
    let numbers: HashMap<u16, u16> = lines
        .iter()
        .map(|(offset, number, ..)| {
            (
                base.wrapping_add(*offset as u16).wrapping_sub(1),
                *number
            )
        })
        .collect();
    Ok(lines
        .into_iter()
        .map(|(offset, number, mut tokens, length)| {
            for token in &mut tokens {
                if let BasicToken::Constant(BasicTokenNoPrefix::LineMemoryAddressPointer, value) =
                    token
                    && let Some(&target) = value.as_integer().and_then(|a| numbers.get(&a))
                {
                    let [low, high] = target.to_le_bytes();
                    *token = BasicToken::Constant(
                        BasicTokenNoPrefix::LineNumber,
                        BasicValue::new_integer_by_bytes(low, high)
                    );
                }
            }
            let addr = base.wrapping_add(offset as u16);
            MemoryLine {
                addr,
                number,
                length: length as u16,
                statements: statements(addr, length, &tokens),
                tokens,
                hidden: if !listed.contains(&offset) {
                    Some(Hidden::Length)
                }
                else if number == 0 {
                    Some(Hidden::LineZero)
                }
                else {
                    None
                }
            }
        })
        .collect())
}

/// The program in `memory`: see [`program_lines`].
pub fn program_lines_in(
    memory: &(impl BasicMemory + ?Sized),
    version: BasicVersion
) -> Result<Vec<MemoryLine>, String> {
    let state = ProgramState::read(memory, version);
    program_lines(&state.program_bytes(memory), state.prog_start)
}

/// The program as text, hidden lines included (`LIST` shows the others only).
pub fn listing_text(lines: &[MemoryLine]) -> String {
    let mut text = String::new();
    for line in lines {
        let statements: Vec<&str> = line.statements.iter().map(|s| s.text.as_str()).collect();
        text.push_str(&format!("{} {}\n", line.number, statements.join(":")));
    }
    text
}

/// Split a line (at `addr`, `length` bytes) at its `:`.
fn statements(addr: u16, length: usize, tokens: &[BasicToken]) -> Vec<MemoryStatement> {
    let first = addr.wrapping_add(3);
    let last = addr.wrapping_add(length as u16 - 1);
    let mut statements = Vec::new();
    let mut current = MemoryStatement {
        addr: first,
        end: last,
        colon: false,
        text: String::new(),
        vars: Vec::new()
    };
    let mut position = addr.wrapping_add(4);
    for token in tokens {
        if token.is_statement_separator() {
            current.end = position;
            let next = MemoryStatement {
                addr: position,
                end: last,
                colon: true,
                text: String::new(),
                vars: Vec::new()
            };
            statements.push(std::mem::replace(&mut current, next));
        }
        else if matches!(
            token,
            BasicToken::SimpleToken(BasicTokenNoPrefix::EndOfTokenisedLine)
        ) {
            break;
        }
        else {
            current.text.push_str(&token.to_string());
            if let BasicToken::Variable(..) = token {
                let name = token.to_string().trim().to_owned();
                if !current.vars.contains(&name) {
                    current.vars.push(name);
                }
            }
        }
        position = position.wrapping_add(token.as_bytes().len() as u16);
    }
    statements.push(current);
    // token lengths not adding up to the line's: one statement
    if position != last {
        let text = statements
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(":");
        let vars = statements.iter().flat_map(|s| s.vars.clone()).collect();
        return vec![MemoryStatement {
            addr: first,
            end: last,
            colon: false,
            text,
            vars
        }];
    }
    for statement in &mut statements {
        statement.text = statement.text.trim().to_owned();
    }
    statements
}

// ------------------------------------------------------------------ the variables

/// The type of a variable: its values' size less 1 in memory (1, 2, 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VarKind {
    Integer,
    Real,
    String,
    /// A `DEF FN` (its result's type is in its name's mark).
    DefFn
}

impl VarKind {
    fn of(type_byte: u8) -> Option<Self> {
        match type_byte {
            1 => Some(Self::Integer),
            2 => Some(Self::String),
            4 => Some(Self::Real),
            _ => None
        }
    }

    /// `%`, `$` or `!`.
    pub fn mark(self) -> &'static str {
        match self {
            Self::Integer => "%",
            Self::String => "$",
            Self::Real => "!",
            Self::DefFn => ""
        }
    }

    /// The bytes of a value.
    pub fn size(self) -> u16 {
        match self {
            Self::Integer => 2,
            Self::String => 3,
            Self::Real | Self::DefFn => 5
        }
    }
}

/// A value, as the program sees it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Integer(i16),
    Real(f64),
    String(String)
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Integer(v) => write!(f, "{v}"),
            Self::Real(v) => write!(f, "{v}"),
            Self::String(v) => write!(f, "{v:?}")
        }
    }
}

/// A scalar variable, or a `DEF FN`.
#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    /// As written, with its type mark (`a%`, `name$`, `x!`, `FNf!`).
    pub name: String,
    pub kind: VarKind,
    /// Where its value is (a `DEF FN`: its definition in the program).
    pub addr: u16,
    /// `None` for a `DEF FN`.
    pub value: Option<Value>
}

/// An array.
#[derive(Debug, Clone, PartialEq)]
pub struct Array {
    /// As written, with its type mark (`m%`).
    pub name: String,
    pub kind: VarKind,
    /// Where its first element is.
    pub addr: u16,
    /// The highest index of each dimension, as `DIM` gave them.
    pub dims: Vec<u16>,
    /// The elements, the first index changing fastest (`m(0,0)`, `m(1,0)`, …), as many as
    /// asked at most.
    pub values: Vec<Value>
}

impl Array {
    /// The elements in all.
    pub fn len(&self) -> usize {
        // saturating: on garbage memory the sizes can be anything
        self.dims
            .iter()
            .fold(1usize, |n, &d| n.saturating_mul(d as usize + 1))
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The indices of the `n`th element.
    pub fn indices(&self, n: usize) -> Vec<usize> {
        indices(&self.dims, n)
    }
}

/// The indices of the `n`th element of an array of `dims` (`DIM` bounds), the first index
/// changing fastest.
pub fn indices(dims: &[u16], mut n: usize) -> Vec<usize> {
    dims.iter()
        .map(|&d| {
            let size = d as usize + 1;
            let i = n % size;
            n /= size;
            i
        })
        .collect()
}

/// The links followed in a chain at most (a chain a program overwrote must not loop).
const MAX_LINKS: usize = 4096;

/// An entry of a chain: its name, type, and where its data starts.
struct Entry {
    name: String,
    kind: Option<VarKind>,
    data: u16
}

/// The entries of the chain whose head is at `head`, linked by offsets from the byte before
/// `base` (0 ends it). An entry: the next one's offset (2 bytes), the name (7-bit, the last
/// character with bit 7 set; the ROM upper-cases it by clearing bit 5, so the digits are
/// `&10`-`&19` and `.` is `&0E`), the type (1 integer, 2 string, 4 real; `&40` more for a `DEF FN`), the data.
fn chain(memory: &(impl BasicMemory + ?Sized), head: u16, base: u16) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut offset = memory.deek(head);
    let mut seen = HashSet::new();
    while offset != 0 && entries.len() < MAX_LINKS && seen.insert(offset) {
        let at = base.wrapping_sub(1).wrapping_add(offset);
        let next = memory.deek(at);
        let mut name = String::new();
        let mut cursor = at.wrapping_add(2);
        loop {
            let byte = memory.peek(cursor);
            cursor = cursor.wrapping_add(1);
            name.push(match byte & 0x7F {
                c @ 0x10..=0x19 => (b'0' + c - 0x10) as char,
                0x0E => '.',
                c => (c as char).to_ascii_lowercase()
            });
            if byte & 0x80 != 0 || name.len() > 40 {
                break;
            }
        }
        entries.push(Entry {
            name,
            // a DEF FN's type has &40 added (`prob_alloc_space_for_a_DEF_FN`, `or $40`)
            kind: VarKind::of(memory.peek(cursor) & !0x40),
            data: cursor.wrapping_add(1)
        });
        offset = next;
    }
    entries
}

/// The value of type `kind` at `addr` (a string's text read where its descriptor points).
pub fn value_at(memory: &(impl BasicMemory + ?Sized), kind: VarKind, addr: u16) -> Value {
    match kind {
        VarKind::Integer => Value::Integer(memory.deek(addr) as i16),
        VarKind::String => {
            let length = memory.peek(addr);
            let text = memory.deek(addr.wrapping_add(1));
            Value::String(
                (0..length as u16)
                    .map(|i| memory.peek(text.wrapping_add(i)) as char)
                    .collect()
            )
        },
        VarKind::Real | VarKind::DefFn => {
            let bytes: [u8; 5] =
                std::array::from_fn(|i| memory.peek(addr.wrapping_add(i as u16)));
            Value::Real(BasicFloat::from_bytes(bytes).to_f64())
        }
    }
}

/// The scalar variables (`A` to `Z`), then the `DEF FN`s.
pub fn variables(memory: &(impl BasicMemory + ?Sized), version: BasicVersion) -> Vec<Variable> {
    let ws = version.workspace();
    let base = memory.deek(ws.variables_start);
    let mut variables = Vec::new();
    for letter in 0..26 {
        for entry in chain(memory, ws.variable_heads + 2 * letter, base) {
            let kind = entry.kind.unwrap_or(VarKind::Real);
            variables.push(Variable {
                name: format!("{}{}", entry.name, kind.mark()),
                kind,
                addr: entry.data,
                value: Some(value_at(memory, kind, entry.data))
            });
        }
    }
    for entry in chain(memory, ws.def_fn_head, base) {
        variables.push(Variable {
            name: format!(
                "FN{}{}",
                entry.name,
                entry.kind.map(VarKind::mark).unwrap_or_default()
            ),
            kind: VarKind::DefFn,
            addr: memory.deek(entry.data),
            value: None
        });
    }
    variables
}

/// The arrays (real, integer, then string ones), `limit` elements of each at most.
///
/// After an array's type: the size of what follows (2 bytes), the number of dimensions
/// (1 byte), the size of each (the `DIM` bound + 1, 2 bytes, the last dimension first), the
/// elements, the first index changing fastest.
pub fn arrays(
    memory: &(impl BasicMemory + ?Sized),
    version: BasicVersion,
    limit: usize
) -> Vec<Array> {
    let ws = version.workspace();
    let base = memory.deek(ws.arrays_start);
    let end = memory.deek(ws.arrays_end);
    let mut arrays = Vec::new();
    for head in [ws.real_array_head, ws.int_array_head, ws.string_array_head] {
        for entry in chain(memory, head, base) {
            let kind = entry.kind.unwrap_or(VarKind::Real);
            let count = memory.peek(entry.data.wrapping_add(2)) as u16;
            let mut sizes: Vec<u16> = (0..count)
                .map(|i| memory.deek(entry.data.wrapping_add(3 + 2 * i)))
                .collect();
            sizes.reverse();
            let first = entry.data.wrapping_add(3 + 2 * count);
            let elements = sizes
                .iter()
                .fold(1usize, |n, &s| n.saturating_mul(s as usize));
            let values = (0..elements.min(limit))
                .map(|i| first.wrapping_add((i as u16).wrapping_mul(kind.size())))
                .take_while(|&a| a < end)
                .map(|a| value_at(memory, kind, a))
                .collect();
            arrays.push(Array {
                name: format!("{}{}", entry.name, kind.mark()),
                kind,
                addr: first,
                dims: sizes.iter().map(|s| s.saturating_sub(1)).collect(),
                values
            });
        }
    }
    arrays
}

/// `DEFINT` / `DEFSTR` / `DEFREAL` of `a` to `z`.
pub fn default_types(memory: &(impl BasicMemory + ?Sized), version: BasicVersion) -> [VarKind; 26] {
    let ws = version.workspace();
    std::array::from_fn(|i| {
        match memory.peek(ws.default_types + i as u16) {
            2 => VarKind::Integer,
            3 => VarKind::String,
            _ => VarKind::Real
        }
    })
}

// ------------------------------------------------------------------ the execution stack

/// What an entry of the execution stack is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StackKind {
    Gosub,
    For,
    While
}

/// An entry of the `GOSUB` / `FOR` / `WHILE` stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackEntry {
    pub kind: StackKind,
    /// Where it is in the stack.
    pub addr: u16,
    /// The line of the `GOSUB`, `FOR` or `WHILE` (`None`: direct mode).
    pub line: Option<u16>,
    /// Where it goes back to (`RETURN`'s, `NEXT`'s loop, `WEND`'s exit).
    pub resume: u16,
    /// `GOSUB`: 0 normal, 1 an event (`EVERY`, `AFTER`), 2 `ON BREAK`. `FOR`: the address of
    /// the control variable's value.
    pub detail: Option<u16>
}

/// The entries of the `GOSUB` / `FOR` / `WHILE` stack, innermost first. Each ends with its
/// length: 6 a `GOSUB`, 7 a `WHILE`, 16 an integer `FOR`, 22 a real one.
pub fn execution_stack(
    memory: &(impl BasicMemory + ?Sized),
    version: BasicVersion
) -> Vec<StackEntry> {
    let ws = version.workspace();
    let mut top = memory.deek(ws.stack_pointer);
    let mut entries = Vec::new();
    if !(ws.stack_start..=ws.stack_last.wrapping_add(1)).contains(&top) {
        return entries; // not set up yet
    }
    let line_of = |field: u16| (field != 0).then(|| memory.deek(field));
    while top > ws.stack_start {
        let length = memory.peek(top - 1) as u16;
        if length == 0 || top < ws.stack_start + length {
            break;
        }
        let start = top - length;
        let word = |offset: u16| memory.deek(start + offset);
        let entry = match length {
            6 => {
                StackEntry {
                    kind: StackKind::Gosub,
                    addr: start,
                    line: line_of(word(3)),
                    resume: word(1),
                    detail: Some(memory.peek(start) as u16)
                }
            },
            7 => {
                StackEntry {
                    kind: StackKind::While,
                    addr: start,
                    line: line_of(word(0)),
                    resume: word(2),
                    detail: None
                }
            },
            16 | 22 => {
                StackEntry {
                    kind: StackKind::For,
                    addr: start,
                    line: line_of(word(length - 7)),
                    resume: word(length - 9),
                    detail: Some(word(0))
                }
            },
            _ => break // not an entry
        };
        entries.push(entry);
        top = start;
    }
    entries
}

/// How many `GOSUB`s the program is in.
pub fn gosub_depth(memory: &(impl BasicMemory + ?Sized), version: BasicVersion) -> usize {
    execution_stack(memory, version)
        .iter()
        .filter(|e| e.kind == StackKind::Gosub)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BasicProgram;

    /// A line hidden by the length of the line before is listed, hidden.
    #[test]
    fn a_hidden_line_is_listed_as_such() {
        let mut program = BasicProgram::parse("10 a=1\n20 a=a+5:b=2\n30 END\n").unwrap();
        program.hide_lines(&[20]).unwrap();
        let bytes = program.as_bytes();
        let lines = program_lines(&bytes, 0x170).unwrap();
        let shown: Vec<_> = lines.iter().map(|l| (l.number, l.hidden)).collect();
        assert_eq!(shown, vec![
            (10, None),
            (20, Some(Hidden::Length)),
            (30, None)
        ]);
        assert_eq!(lines[1].statements.len(), 2);
        assert_eq!(lines[1].statements[1].text, "b=2");
        assert_eq!(lines[1].statements[0].addr, lines[1].addr + 3);
    }

    /// A 0 byte inside a constant does not end a line.
    #[test]
    fn a_zero_in_a_constant_does_not_end_a_line() {
        let program = BasicProgram::parse("10 a=256:b=512\n20 END\n").unwrap();
        let lines = program_lines(&program.as_bytes(), 0x170).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].statements[1].text, "b=512");
    }

    /// A memory holding a chain of two scalars and an array.
    #[test]
    fn variables_and_arrays_are_decoded() {
        let ws = BasicVersion::V11.workspace();
        let mut ram = vec![0u8; 0x10000];
        let poke16 = |ram: &mut Vec<u8>, a: u16, v: u16| {
            ram[a as usize] = v as u8;
            ram[a as usize + 1] = (v >> 8) as u8;
        };
        let vars = 0x1000;
        poke16(&mut ram, ws.variables_start, vars);
        // a% = -2 (offset 1), then x2! = 0.5 (offset 7)
        poke16(&mut ram, ws.variable_heads, 1);
        ram[vars as usize..vars as usize + 6].copy_from_slice(&[0, 0, b'A' | 0x80, 1, 0xFE, 0xFF]);
        poke16(&mut ram, ws.variable_heads + 2 * (b'X' - b'A') as u16, 7);
        ram[vars as usize + 6..vars as usize + 15]
            .copy_from_slice(&[0, 0, b'X', 0x12 | 0x80, 4, 0, 0, 0, 0]);
        ram[vars as usize + 15] = 0x80; // 0.5: mantissa 0, exponent &80
        // an integer array k%(1,2): k%(1,1) = 9
        let area = 0x1020;
        poke16(&mut ram, ws.arrays_start, area);
        poke16(&mut ram, ws.arrays_end, area + 0x30);
        poke16(&mut ram, ws.int_array_head, 1);
        let header = [0, 0, b'K' | 0x80, 1, 0, 0, 2, 3, 0, 2, 0];
        ram[area as usize..area as usize + header.len()].copy_from_slice(&header);
        let first = area as usize + header.len();
        ram[first + 2 * 3] = 9; // (1,1): 1 + 2 * 1
        let memory = ram.as_slice();
        let found = variables(memory, BasicVersion::V11);
        assert_eq!(found[0].name, "a%");
        assert_eq!(found[0].value, Some(Value::Integer(-2)));
        assert_eq!(found[1].name, "x2!");
        assert_eq!(found[1].value, Some(Value::Real(0.5)));
        let found = arrays(memory, BasicVersion::V11, 100);
        assert_eq!(found[0].name, "k%");
        assert_eq!(found[0].dims, vec![1, 2]);
        assert_eq!(found[0].values.len(), 6);
        assert_eq!(found[0].values[3], Value::Integer(9));
        assert_eq!(found[0].indices(3), vec![1, 1]);
    }
}

#[cfg(test)]
mod fn_tests {
    use crate::BasicProgram;

    /// `DEF FN` and `FN` as the ROM stores them (typed on a 6128): the name after the `FN`
    /// token is a variable.
    #[test]
    fn def_fn_and_fn_are_tokenised_as_the_rom() {
        let def = BasicProgram::parse("70 DEF FNf(x)=x*2\n").unwrap().as_bytes();
        assert_eq!(def, vec![
            25, 0, 70, 0, 141, 32, 228, 13, 0, 0, 230, 40, 13, 0, 0, 248, 41, 239, 13, 0, 0, 248,
            246, 16, 0, 0, 0
        ]);
        let call = BasicProgram::parse("80 y=FNf(3)\n").unwrap().as_bytes();
        assert_eq!(call, vec![
            18, 0, 80, 0, 13, 0, 0, 249, 239, 228, 13, 0, 0, 230, 40, 17, 41, 0, 0, 0
        ]);
    }
}

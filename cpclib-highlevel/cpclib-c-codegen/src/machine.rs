//! The instructions of a function, as the generator and the optimiser see them: only
//! those the generator writes, with what they read and modify.

use std::fmt::Write;

use cpclib_c_front::ir::{Label, Timer};

use crate::timing;

/// A set of registers
pub(crate) type Regs = u16;

pub(crate) const A: Regs = 1;
pub(crate) const B: Regs = 1 << 1;
pub(crate) const C: Regs = 1 << 2;
pub(crate) const D: Regs = 1 << 3;
pub(crate) const E: Regs = 1 << 4;
pub(crate) const H: Regs = 1 << 5;
pub(crate) const L: Regs = 1 << 6;
/// The zero and the sign flags
pub(crate) const FZ: Regs = 1 << 7;
/// The carry
pub(crate) const FC: Regs = 1 << 8;
pub(crate) const IX: Regs = 1 << 9;
pub(crate) const IY: Regs = 1 << 10;
pub(crate) const FLAGS: Regs = FZ | FC;
pub(crate) const ALL: Regs = (1 << 11) - 1;

const NAMES: [&str; 7] = ["a", "b", "c", "d", "e", "h", "l"];

/// One of the 7 registers of a byte, by its number in [`Regs`]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct R8(pub u8);

impl R8 {
    pub const A: Self = Self(0);

    pub fn bit(self) -> Regs {
        1 << self.0
    }

    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub fn name(self) -> &'static str {
        NAMES[self.index()]
    }

    fn parse(name: &str) -> Option<Self> {
        NAMES.iter().position(|n| *n == name).map(|i| Self(i as u8))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pair {
    BC,
    DE,
    HL,
    AF,
    IX,
    IY
}

impl Pair {
    pub fn bits(self) -> Regs {
        match self {
            Self::BC => B | C,
            Self::DE => D | E,
            Self::HL => H | L,
            // the flags are never the reason to keep it
            Self::AF => A,
            Self::IX => IX,
            Self::IY => IY
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::BC => "bc",
            Self::DE => "de",
            Self::HL => "hl",
            Self::AF => "af",
            Self::IX => "ix",
            Self::IY => "iy"
        }
    }

    /// For the three first ones
    pub fn high(self) -> R8 {
        match self {
            Self::BC => R8(1),
            Self::DE => R8(3),
            _ => R8(5)
        }
    }

    pub fn low(self) -> R8 {
        R8(self.high().0 + 1)
    }

    pub fn has_halves(self) -> bool {
        matches!(self, Self::BC | Self::DE | Self::HL)
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "bc" => Self::BC,
            "de" => Self::DE,
            "hl" => Self::HL,
            "af" => Self::AF,
            "ix" => Self::IX,
            "iy" => Self::IY,
            _ => return None
        })
    }
}

/// Half of IX or IY
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Half(pub u8);

impl Half {
    pub const COUNT: u8 = 4;

    pub fn name(self) -> &'static str {
        ["ixl", "ixh", "iyl", "iyh"][self.0 as usize]
    }

    /// The pair
    pub fn bits(self) -> Regs {
        if self.0 < 2 { IX } else { IY }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Arg {
    R(R8),
    X(Half),
    P(Pair),
    /// What a pair points to
    Ind(Pair),
    /// A number, or an address
    Imm(String),
    /// What is in memory at an address
    Mem(String),
    /// A variable nobody else can see, and the first of its bytes that is used
    Var(usize, u8),
    To(Label),
    /// A condition
    If(&'static str)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Insn {
    pub op: &'static str,
    pub args: Vec<Arg>,
    /// For the calls, and what ends the function
    pub reads: Regs,
    pub writes: Regs,
    /// It has to stay, even when its result is not used
    pub keep: bool,
    pub note: Option<String>
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    Label(Label),
    Op(Insn),
    /// A comment
    Note(String),
    /// A line for the assembler, that changes nothing
    Mark(String),
    /// What we know nothing of
    Opaque(String),
    /// A number of nops, during which nothing changes
    Wait(u32),
    /// What is between them has a duration
    Timer(Timer),
    TimerEnd(Label)
}

const OPS: &[&str] = &[
    "ld", "push", "pop", "inc", "dec", "add", "adc", "sub", "sbc", "and", "or", "xor", "cp", "neg",
    "cpl", "bit", "sla", "sra", "srl", "rl", "rr", "rrca", "rlca", "ex", "ldi", "ldir", "call",
    "jp", "djnz", "ret", "ei", "out"
];

impl Arg {
    fn parse(text: &str) -> Self {
        if let Some(inside) = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
            return match Pair::parse(inside) {
                Some(pair) => Self::Ind(pair),
                None => Self::Mem(inside.to_owned())
            };
        }
        if let Some(reg) = R8::parse(text) {
            return Self::R(reg);
        }
        match Pair::parse(text) {
            Some(pair) => Self::P(pair),
            None => Self::Imm(text.to_owned())
        }
    }

    /// The registers needed to read it
    pub fn bits(&self) -> Regs {
        match self {
            Self::R(r) => r.bit(),
            Self::X(half) => half.bits(),
            Self::P(p) | Self::Ind(p) => p.bits(),
            _ => 0
        }
    }

    pub fn is_memory(&self) -> bool {
        matches!(self, Self::Mem(_) | Self::Var(..))
    }

    pub fn is_reg(&self) -> bool {
        matches!(self, Self::R(_))
    }
}

impl From<R8> for Arg {
    fn from(r: R8) -> Self {
        Self::R(r)
    }
}

impl From<Pair> for Arg {
    fn from(p: Pair) -> Self {
        Self::P(p)
    }
}

impl Insn {
    pub fn new(op: &'static str, args: Vec<Arg>) -> Self {
        Self {
            op,
            args,
            reads: 0,
            writes: 0,
            keep: false,
            note: None
        }
    }

    pub fn ld(to: impl Into<Arg>, from: impl Into<Arg>) -> Self {
        Self::new("ld", vec![to.into(), from.into()])
    }

    /// What the generator writes
    pub fn parse(text: &str) -> Self {
        let (op, args) = text.split_once(' ').unwrap_or((text, ""));
        let op = OPS
            .iter()
            .find(|o| **o == op)
            .unwrap_or_else(|| unreachable!("the generator does not write `{text}`"));
        let args = args
            .split(',')
            .filter(|a| !a.is_empty())
            .map(Arg::parse)
            .collect();
        Self::new(op, args)
    }

    pub fn target(&self) -> Option<Label> {
        self.args.iter().find_map(|a| {
            match a {
                Arg::To(l) => Some(*l),
                _ => None
            }
        })
    }

    /// Nothing runs after it
    pub fn is_final(&self) -> bool {
        match self.op {
            "ret" => self.args.is_empty(),
            "jp" => self.args.len() == 1,
            _ => false
        }
    }

    /// `ld` to a register other than A, `inc`, `dec`, or a computation, with a byte that is in
    /// memory: HL is needed to do it
    pub fn through_hl(&self) -> bool {
        match (self.op, self.args.as_slice()) {
            ("ld", [Arg::R(r), from]) => *r != R8::A && from.is_memory(),
            ("inc" | "dec", [at]) => at.is_memory(),
            ("add" | "sub" | "sbc" | "and" | "or" | "xor" | "cp", args) => {
                args.last().is_some_and(Arg::is_memory)
            },
            _ => false
        }
    }

    /// The registers it reads and those it modifies
    pub fn effects(&self) -> (Regs, Regs) {
        let bits = |i: usize| self.args.get(i).map_or(0, Arg::bits);
        let (mut reads, mut writes) = match self.op {
            "ld" => {
                match &self.args[0] {
                    Arg::R(_) | Arg::P(_) => (bits(1), bits(0)),
                    // the other half stays
                    Arg::X(_) => (bits(0) | bits(1), bits(0)),
                    to => (to.bits() | bits(1), 0)
                }
            },
            "push" => (bits(0), 0),
            "pop" => {
                let flags = if self.args[0] == Arg::P(Pair::AF) {
                    FLAGS
                }
                else {
                    0
                };
                (0, bits(0) | flags)
            },
            "inc" | "dec" => {
                match &self.args[0] {
                    Arg::P(p) => (p.bits(), p.bits()),
                    Arg::X(half) => (half.bits(), half.bits() | FZ),
                    arg => (arg.bits(), (if arg.is_reg() { arg.bits() } else { 0 }) | FZ)
                }
            },
            "add" if self.args[0] == Arg::P(Pair::HL) => (bits(0) | bits(1), H | L | FC),
            "adc" | "sbc" if self.args[0] == Arg::P(Pair::HL) => {
                (bits(0) | bits(1) | FC, H | L | FLAGS)
            },
            // all the bits are the carry
            "sbc" if self.args[1] == Arg::R(R8::A) => (FC, A | FLAGS),
            "sbc" => (A | FC | bits(1), A | FLAGS),
            "add" => (A | bits(1), A | FLAGS),
            "xor" | "sub" if self.args[0] == Arg::R(R8::A) => (0, A | FLAGS),
            "sub" | "and" | "or" | "xor" => (A | bits(0), A | FLAGS),
            "cp" => (A | bits(0), FLAGS),
            "neg" => (A, A | FLAGS),
            "cpl" => (A, A),
            "bit" => (bits(1), FZ),
            "sla" | "sra" | "srl" => (bits(0), bits(0) | FLAGS),
            "rl" | "rr" => (bits(0) | FC, bits(0) | FLAGS),
            "rrca" | "rlca" => (A, A | FC),
            "ex" => (D | E | H | L, D | E | H | L),
            // the low half of the port has no importance for the Gate Array
            "out" => (B | bits(1), 0),
            "ldi" | "ldir" => (B | C | D | E | H | L, B | C | D | E | H | L),
            // `dec b` and `jp nz` when it is too far
            "djnz" => (B, B | FZ),
            "jp" => {
                match self.args.first() {
                    Some(Arg::If("z" | "nz")) => (FZ, 0),
                    Some(Arg::If(_)) => (FC, 0),
                    _ => (0, 0)
                }
            },
            _ => (0, 0)
        };
        if self.through_hl() {
            writes |= H | L;
        }
        reads |= self.reads;
        writes |= self.writes;
        (reads, writes)
    }

    /// What it modifies besides the registers and the private variables, or does
    pub fn has_effects(&self) -> bool {
        if self.keep {
            return true;
        }
        match self.op {
            "ld" => matches!(self.args[0], Arg::Mem(_) | Arg::Ind(_)),
            "inc" | "dec" => matches!(self.args[0], Arg::Ind(_)),
            "push" | "pop" | "ldi" | "ldir" | "call" | "jp" | "djnz" | "ret" | "ei" | "out" => true,
            _ => false
        }
    }

    /// The bytes of the private variable it uses: its number, a mask of its bytes,
    /// and whether they are written
    pub fn variable(&self) -> Option<(usize, u8, bool)> {
        let (i, var, offset) = self.args.iter().enumerate().find_map(|(i, a)| {
            match a {
                Arg::Var(v, offset) => Some((i, *v, *offset)),
                _ => None
            }
        })?;
        let is_word = self.args.iter().any(|a| matches!(a, Arg::P(_)));
        let mask = if is_word { 3 } else { 1 << offset };
        Some((var, mask, self.op == "ld" && i == 0))
    }

    /// Duration in nops, when a jump is taken
    pub fn nops(&self) -> usize {
        let hl = if self.through_hl() { 3 } else { 0 };
        hl + match (self.op, self.args.as_slice()) {
            ("ld", [Arg::R(_), Arg::R(_)]) => 1,
            ("ld", [Arg::R(R8::A), from]) if from.is_memory() => 4,
            ("ld", [Arg::R(_), _]) => 2,
            ("ld", [Arg::P(Pair::HL), from]) if from.is_memory() => 5,
            ("ld", [Arg::P(_), from]) if from.is_memory() => 6,
            ("ld", [Arg::P(_), _]) => 3,
            ("ld", [to, Arg::R(_)]) if to.is_memory() => 4,
            ("ld", [to, Arg::P(Pair::HL)]) if to.is_memory() => 5,
            ("ld", [to, _]) if to.is_memory() => 6,
            ("ld", [_, Arg::Imm(_)]) => 3,
            ("ld", _) => 2,
            ("push", [Arg::P(Pair::IX | Pair::IY)]) => 5,
            ("pop", [Arg::P(Pair::IX | Pair::IY)]) => 4,
            ("push", _) => 4,
            ("inc" | "dec", [Arg::P(_) | Arg::X(_)]) => 2,
            ("inc" | "dec", [at]) if !at.is_reg() => 3,
            ("add", [Arg::P(_), _]) => 3,
            ("adc" | "sbc", [Arg::P(_), _]) => 4,
            ("add" | "sub" | "sbc" | "and" | "or" | "xor" | "cp", args) => {
                1 + !args.last().unwrap().is_reg() as usize
            },
            ("neg" | "bit" | "sla" | "sra" | "srl" | "rl" | "rr", _) => 2,
            ("ldi" | "call", _) => 5,
            ("djnz" | "out", _) => 4,
            ("jp" | "pop" | "ret", _) => 3,
            _ => 1
        }
    }

    /// The bytes it takes, once written
    fn size(&self) -> usize {
        let prefix = self.args.iter().any(|a| matches!(a, Arg::X(_))) as usize;
        let hl = if self.through_hl() { 3 } else { 0 };
        hl + prefix
            + match (self.op, self.args.as_slice()) {
                ("ld", [Arg::R(R8::A), from]) if from.is_memory() => 3,
                ("ld", [Arg::R(_), Arg::Imm(_)]) => 2,
                ("ld", [Arg::R(_), _]) => 1,
                ("ld", [Arg::Ind(_), Arg::Imm(_)]) => 2,
                ("ld", [Arg::Ind(_), _]) => 1,
                // the longest ones
                ("ld", _) => 4,
                ("push" | "pop", [Arg::P(Pair::IX | Pair::IY)]) => 2,
                ("add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp", args) => {
                    1 + matches!(args.last(), Some(Arg::Imm(_))) as usize
                        + (matches!(self.op, "adc" | "sbc") && args[0] == Arg::P(Pair::HL)) as usize
                },
                (
                    "neg" | "bit" | "sla" | "sra" | "srl" | "rl" | "rr" | "ldi" | "ldir" | "djnz"
                    | "out",
                    _
                ) => 2,
                ("call" | "jp", _) => 3,
                _ => 1
            }
    }
}

/// What the names of the labels and of the variables are
pub(crate) trait Names {
    fn label(&self, label: Label) -> String;
    fn variable(&self, variable: usize) -> &str;
}

fn show(arg: &Arg, names: &impl Names) -> String {
    match arg {
        Arg::R(r) => r.name().to_owned(),
        Arg::X(half) => half.name().to_owned(),
        Arg::P(p) => p.name().to_owned(),
        Arg::Ind(p) => format!("({})", p.name()),
        Arg::Imm(text) => text.clone(),
        Arg::Mem(at) => format!("({at})"),
        Arg::Var(v, 0) => format!("({})", names.variable(*v)),
        Arg::Var(v, offset) => format!("({}+{offset})", names.variable(*v)),
        Arg::To(label) => names.label(*label),
        Arg::If(condition) => (*condition).to_owned()
    }
}

/// The jumps that are near enough for `jr`, which is never slower on a CPC
pub(crate) fn short_jumps(items: &[Item]) -> Vec<bool> {
    let mut short = vec![false; items.len()];
    loop {
        // what we know nothing of is too long for any `jr`
        let mut at = Vec::with_capacity(items.len());
        let mut position = 0i64;
        for (i, item) in items.iter().enumerate() {
            at.push(position);
            position += match item {
                Item::Op(op) if op.op == "djnz" => 4 - 2 * short[i] as i64,
                Item::Op(op) => op.size() as i64 - short[i] as i64,
                Item::Opaque(_) => 1000,
                Item::Wait(nops) => timing::wait(*nops).1 as i64,
                _ => 0
            };
        }
        let places: std::collections::HashMap<Label, i64> = items
            .iter()
            .zip(&at)
            .filter_map(|(item, at)| {
                match item {
                    Item::Label(l) => Some((*l, *at)),
                    _ => None
                }
            })
            .collect();
        let mut changed = false;
        for (i, item) in items.iter().enumerate() {
            if let Item::Op(op) = item
                && matches!(op.op, "jp" | "djnz")
                && !short[i]
                && let Some(to) = op.target().and_then(|l| places.get(&l))
                && (-120..=120).contains(&(to - at[i]))
            {
                short[i] = true;
                changed = true;
            }
        }
        if !changed {
            return short;
        }
    }
}

/// The BASM source. In a function that is `exact`, a conditional jump has to last the same
/// when it jumps and when it does not: this is `jp`.
pub(crate) fn write(items: &[Item], names: &impl Names, optimised: bool, exact: bool) -> String {
    let mut out = String::new();
    let mut short = if optimised {
        short_jumps(items)
    }
    else {
        vec![false; items.len()]
    };
    if exact {
        for (item, short) in items.iter().zip(&mut short) {
            *short &= matches!(item, Item::Op(op) if op.is_final());
        }
    }
    let mut note = None;
    for (item, short) in items.iter().zip(short) {
        let insn = match item {
            Item::Label(l) => {
                let _ = writeln!(out, "{}:", names.label(*l));
                continue;
            },
            Item::Note(text) => {
                if note != Some(text) {
                    let _ = writeln!(out, "    ; {text}");
                }
                note = Some(text);
                continue;
            },
            Item::Mark(text) => {
                let _ = writeln!(out, "{text}");
                continue;
            },
            Item::Opaque(text) => {
                out.push_str(text);
                continue;
            },
            Item::Wait(nops) => {
                let _ = writeln!(out, "    ; wait {nops} nops");
                for line in timing::wait(*nops).0 {
                    let _ = writeln!(out, "    {line}");
                }
                continue;
            },
            Item::Timer(timer) => {
                let what = if timer.turn { "each turn: " } else { "" };
                let _ = writeln!(out, "    ; {what}{} nops", timer.nops);
                continue;
            },
            Item::TimerEnd(_) => continue,
            Item::Op(insn) => insn
        };
        let mut args: Vec<String> = insn.args.iter().map(|a| show(a, names)).collect();
        if insn.through_hl() {
            let from = args.last_mut().unwrap();
            let _ = writeln!(out, "    ld hl,{}", from.trim_matches(['(', ')']));
            *from = "(hl)".into();
        }
        let op = match insn.op {
            "jp" if short => "jr",
            "djnz" if optimised && !short => {
                args.insert(0, "nz".into());
                out.push_str("    dec b\n");
                "jp"
            },
            op => op
        };
        let _ = write!(out, "    {op}");
        if !args.is_empty() {
            let _ = write!(out, " {}", args.join(","));
        }
        if let Some(text) = &insn.note {
            let _ = write!(out, " ; {text}");
        }
        out.push('\n');
    }
    out
}

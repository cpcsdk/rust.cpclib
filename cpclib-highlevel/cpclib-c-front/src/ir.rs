//! The intermediate representation: a flat list of statements, over typed trees.
//!
//! It knows nothing of C types, only of 8, 16 and 32 bits, and is not tied to C.

use std::rc::Rc;

use cpclib_c_preproc::Loc;

/// The name of something in memory, as it is spelled in the assembly source
pub type Sym = Rc<str>;
pub type Label = usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Width {
    /// 8 bits
    B,
    /// 16 bits
    W,
    /// 32 bits
    L
}

impl Width {
    pub fn bytes(self) -> u16 {
        match self {
            Self::B => 1,
            Self::W => 2,
            Self::L => 4
        }
    }

    pub fn bits(self) -> u32 {
        self.bytes() as u32 * 8
    }

    /// The biggest number without sign
    pub fn biggest(self) -> u32 {
        u32::MAX >> (32 - self.bits())
    }

    /// The bits of `value` that it can hold, as a number with a sign
    pub fn signed(self, value: u32) -> i64 {
        let unused = 32 - self.bits();
        (((value << unused) as i32) >> unused) as i64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reg {
    A,
    B,
    C,
    D,
    E,
    H,
    L,
    BC,
    DE,
    HL,
    IX,
    IY,
    /// 32 bits, the most significant ones in DE
    DEHL
}

impl Reg {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "a" => Self::A,
            "b" => Self::B,
            "c" => Self::C,
            "d" => Self::D,
            "e" => Self::E,
            "h" => Self::H,
            "l" => Self::L,
            "bc" => Self::BC,
            "de" => Self::DE,
            "hl" => Self::HL,
            "ix" => Self::IX,
            "iy" => Self::IY,
            "dehl" => Self::DEHL,
            _ => return None
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
            Self::C => "c",
            Self::D => "d",
            Self::E => "e",
            Self::H => "h",
            Self::L => "l",
            Self::BC => "bc",
            Self::DE => "de",
            Self::HL => "hl",
            Self::IX => "ix",
            Self::IY => "iy",
            Self::DEHL => "dehl"
        }
    }

    pub fn width(self) -> Width {
        match self {
            Self::BC | Self::DE | Self::HL | Self::IX | Self::IY => Width::W,
            Self::DEHL => Width::L,
            _ => Width::B
        }
    }

    /// Whether the two share a byte
    pub fn overlaps(self, other: Self) -> bool {
        self == other || self.name().contains(other.name()) || other.name().contains(self.name())
    }
}

/// Where the result of a function is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetLoc {
    Reg(Reg),
    Carry,
    Zero
}

/// Where an argument is expected
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgLoc {
    Reg(Reg),
    /// In the function's own variable, named by [`slot_name`]
    Slot(usize)
}

/// The variable of an argument that has no register
pub fn slot_name(function: &str, index: usize) -> Sym {
    format!("{function}.__arg{index}").into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div {
        signed: bool
    },
    Mod {
        signed: bool
    },
    And,
    Or,
    Xor,
    /// The second operand of the shifts is a byte
    Shl,
    Shr {
        signed: bool
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge
}

impl CmpOp {
    /// The one that is true when this one is false
    pub fn inverse(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Ge => Self::Lt,
            Self::Gt => Self::Le,
            Self::Le => Self::Gt
        }
    }

    /// The same one when the operands are exchanged
    pub fn swapped(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Gt => Self::Lt,
            Self::Le => Self::Ge,
            Self::Ge => Self::Le,
            other => other
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Callee {
    Sym(Sym),
    /// A routine at a known address, and its name
    At(u16, Sym),
    Ptr(Box<Expr>)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub callee: Callee,
    pub args: Vec<(Expr, ArgLoc)>,
    /// `None` for `void`
    pub ret: Option<RetLoc>,
    /// Its number in the function, to know where it comes from
    pub site: usize,
    /// What it modifies besides the arguments, the result and the flags, when its
    /// declaration says it
    pub clobbers: Option<Vec<Reg>>
}

impl Call {
    /// A call by pointer whose address goes in HL, as no argument is there. Otherwise,
    /// the address is written in the instruction, which an interrupt could do too.
    pub fn is_through_hl(&self) -> bool {
        matches!(self.callee, Callee::Ptr(_))
            && !self
                .args
                .iter()
                .any(|(_, at)| matches!(at, ArgLoc::Reg(reg) if reg.overlaps(Reg::HL)))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub width: Width,
    pub kind: ExprKind
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Const(u32),
    Addr(Sym, i32),
    /// Read at an address
    Load(Box<Expr>),
    /// A [`Self::Load`] that has to be done, once
    Volatile(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    /// To a bigger width
    SExt(Box<Expr>),
    ZExt(Box<Expr>),
    /// To a smaller width
    Trunc(Box<Expr>),
    /// The next ones give a byte, 0 or 1
    Cmp {
        op: CmpOp,
        signed: bool,
        a: Box<Expr>,
        b: Box<Expr>
    },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    LNot(Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Address, and value, which is also the result
    Assign(Box<Expr>, Box<Expr>),
    /// Copy bytes. The result is the address of the copy.
    Copy {
        to: Box<Expr>,
        from: Box<Expr>,
        len: u16,
        /// An instruction for each byte, instead of one for all
        fast: bool
    },
    Call(Box<Call>),
    /// The first one is only evaluated for its effects
    Comma(Box<Expr>, Box<Expr>)
}

#[derive(Clone, Debug)]
pub enum Stmt {
    /// What follows comes from there
    Line(Loc),
    Expr(Expr),
    Label(Label),
    Jump(Label),
    /// Jump when the condition is `when`
    Branch {
        cond: Expr,
        when: bool,
        target: Label
    },
    Switch {
        value: Expr,
        cases: Vec<(u32, Label)>,
        default: Label
    },
    Return(Option<Expr>),
    /// `len` bytes
    Copy {
        to: Sym,
        from: Sym,
        len: u16
    },
    Asm(Rc<str>),
    /// The machine is taken from the firmware, and given back
    Takeover,
    Release,
    /// This number of nops, and nothing else
    Wait(u32),
    /// What follows has an exact duration
    Timer(Timer),
    /// The end of the [`Timer`] of this name
    TimerEnd(Label)
}

/// A part of a function whose duration is given
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timer {
    /// Its name, among the labels of the function
    pub id: Label,
    pub nops: u32,
    /// The duration of each turn of a loop, which comes back here. Otherwise, the one of
    /// what is before the end.
    pub turn: bool,
    pub loc: Loc
}

/// A byte of an initialised variable
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Byte(u8),
    /// The first byte of an address, its [`Cell::AddrHigh`] follows
    Addr(Sym, i32),
    AddrHigh
}

#[derive(Clone, Debug)]
pub struct Data {
    pub sym: Sym,
    /// Its name in C, when it has one
    pub c_name: Option<Rc<str>>,
    /// `None`: only zeros
    pub cells: Option<Vec<Cell>>,
    pub size: u16,
    /// The program never writes there
    pub constant: bool,
    /// Its address is a multiple of it
    pub align: Option<u16>,
    /// The bank of the extended memory it is in, none for the central memory
    pub bank: Option<u8>
}

/// A parameter: where it comes from, and the variable that holds it
#[derive(Clone, Debug)]
pub struct Param {
    pub arg: ArgLoc,
    pub var: Sym,
    pub width: Width
}

/// A variable of a function
#[derive(Clone, Debug)]
pub struct Local {
    pub sym: Sym,
    pub size: u16,
    /// It has to stay in memory
    pub volatile: bool
}

#[derive(Clone, Debug)]
pub struct Function {
    pub name: Sym,
    /// As the user wrote it
    pub c_name: Rc<str>,
    pub loc: Loc,
    pub params: Vec<Param>,
    /// Parameters included
    pub locals: Vec<Local>,
    pub body: Vec<Stmt>,
    pub nb_labels: usize,
    pub ret: Option<Width>,
    /// Never runs with the firmware
    pub bare: bool,
    /// The functions that may come back to this one while it runs: its variables
    /// have to be saved around their calls
    pub reenters: Vec<Sym>,
    /// The same for the calls by address
    pub reenters_by_pointer: bool,
    /// The bank of the extended memory it is in
    pub bank: Option<u8>,
    pub interrupt: Option<Interrupt>,
    /// How long it lasts, without its `ret`
    pub nops: Option<u32>
}

impl Function {
    /// The functions it calls by their name
    pub fn calls(&self) -> Vec<Sym> {
        crate::inline::called(&self.body)
    }
}

/// What is special in a function called by the interrupts
#[derive(Clone, Copy, Debug)]
pub struct Interrupt {
    /// It runs some assembly, that may use IX and IY
    pub saves_index: bool
}

/// How long a function written in assembly lasts, without its `ret`
#[derive(Clone, Debug)]
pub struct Duration {
    pub name: Sym,
    /// Its address, when it is already in memory
    pub at: Option<u16>,
    pub nops: u32,
    /// BASM cannot verify it, and the user knows it
    pub is_trusted: bool
}

/// A whole program, ready to be written
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub functions: Vec<Function>,
    pub data: Vec<Data>,
    pub asm_files: Vec<Rc<str>>,
    /// The functions written in assembly whose duration is given
    pub durations: Vec<Duration>,
    /// What is used but defined nowhere in the C files
    pub externals: Vec<External>
}

#[derive(Clone, Debug)]
pub struct External {
    pub name: Sym,
    /// As the user wrote it
    pub c_name: Rc<str>,
    /// Where it is declared
    pub loc: Loc,
    /// It is declared as a user of the firmware
    pub firmware: bool
}

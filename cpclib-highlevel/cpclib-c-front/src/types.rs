//! The types of C, as they are on the CPC

use std::rc::Rc;

use crate::ir::{ArgLoc, Reg, RetLoc, Width};

#[derive(Clone, Debug)]
pub enum Type {
    Void,
    Bool,
    Int {
        bytes: u8,
        signed: bool
    },
    Ptr(Rc<Type>),
    /// The length is not known yet when `None`
    Array(Rc<Type>, Option<u16>),
    /// Index in [`Structs`]
    Struct(usize),
    Func(Rc<FuncType>),
    /// Each access has to be done: never around an array, `void`, or a function.
    /// It is the same type as what is inside.
    Volatile(Rc<Type>),
    /// What the program does not modify: around [`Type::Volatile`] when there are both,
    /// and never around an array or a function. It is the same type as what is inside.
    Const(Rc<Type>)
}

impl PartialEq for Type {
    fn eq(&self, other: &Self) -> bool {
        match (self.plain(), other.plain()) {
            (Self::Void, Self::Void) | (Self::Bool, Self::Bool) => true,
            (
                Self::Int { bytes, signed },
                Self::Int {
                    bytes: other_bytes,
                    signed: other_signed
                }
            ) => bytes == other_bytes && signed == other_signed,
            (Self::Ptr(a), Self::Ptr(b)) => a == b,
            (Self::Array(a, n), Self::Array(b, m)) => a == b && n == m,
            (Self::Struct(a), Self::Struct(b)) => a == b,
            (Self::Func(a), Self::Func(b)) => a == b,
            _ => false
        }
    }
}

pub const U8: Type = Type::Int {
    bytes: 1,
    signed: false
};
pub const INT: Type = Type::Int {
    bytes: 2,
    signed: true
};
pub const UINT: Type = Type::Int {
    bytes: 2,
    signed: false
};
pub const LONG: Type = Type::Int {
    bytes: 4,
    signed: true
};
pub const ULONG: Type = Type::Int {
    bytes: 4,
    signed: false
};

#[derive(Clone, Debug)]
pub struct ParamType {
    pub name: Option<Rc<str>>,
    pub ty: Type,
    /// `__reg`
    pub reg: Option<Reg>
}

/// What can be said of a function besides its C type
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attributes {
    pub firmware: bool,
    pub bare: bool,
    /// Run while compiling
    pub compile_time: bool,
    /// Its calls are replaced by its body
    pub inline: bool,
    /// Called by the interrupts, and by nothing else
    pub interrupt: bool,
    /// In the extended memory
    pub bank: Option<u8>,
    pub align: Option<u16>,
    pub at: Option<u16>,
    pub nops: Option<u32>,
    pub returns: Option<RetLoc>,
    pub clobbers: Vec<Rc<str>>
}

impl Attributes {
    /// What is said in two places about the same thing
    pub fn add(&mut self, other: &Self) {
        self.firmware |= other.firmware;
        self.bare |= other.bare;
        self.compile_time |= other.compile_time;
        self.inline |= other.inline;
        self.interrupt |= other.interrupt;
        self.bank = self.bank.or(other.bank);
        self.align = self.align.max(other.align);
        self.at = self.at.or(other.at);
        self.nops = self.nops.or(other.nops);
    }
}

#[derive(Clone, Debug)]
pub struct FuncType {
    pub ret: Type,
    pub params: Vec<ParamType>,
    pub attributes: Attributes
}

/// Two functions have the same type when they are called in the same way
impl PartialEq for FuncType {
    fn eq(&self, other: &Self) -> bool {
        self.ret == other.ret
            && self.params.len() == other.params.len()
            && self
                .params
                .iter()
                .zip(&other.params)
                .all(|(a, b)| a.ty == b.ty && a.reg == b.reg)
            && self.return_location() == other.return_location()
            && self.attributes.interrupt == other.attributes.interrupt
    }
}

impl FuncType {
    pub fn return_location(&self) -> Option<RetLoc> {
        match self.ret {
            Type::Void => None,
            _ => {
                Some(self.attributes.returns.unwrap_or_else(|| {
                    RetLoc::Reg(match self.ret.width() {
                        Width::B => Reg::A,
                        Width::W => Reg::HL,
                        Width::L => Reg::DEHL
                    })
                }))
            },
        }
    }

    /// Where each argument goes. The `__reg` are served first, then each
    /// argument takes the first register that is left.
    pub fn arguments(&self) -> Vec<ArgLoc> {
        let mut used: Vec<Reg> = self.params.iter().filter_map(|p| p.reg).collect();
        self.params
            .iter()
            .enumerate()
            .map(|(i, param)| {
                if let Some(reg) = param.reg {
                    return ArgLoc::Reg(reg);
                }
                let candidates: &[Reg] = match param.ty.width() {
                    Width::L => &[Reg::DEHL],
                    Width::W => &[Reg::HL, Reg::DE, Reg::BC],
                    Width::B => &[Reg::A, Reg::C, Reg::B, Reg::E, Reg::D, Reg::L, Reg::H]
                };
                match candidates
                    .iter()
                    .find(|r| !used.iter().any(|u| u.overlaps(**r)))
                {
                    Some(reg) => {
                        used.push(*reg);
                        ArgLoc::Reg(*reg)
                    },
                    None => ArgLoc::Slot(i)
                }
            })
            .collect()
    }
}

impl Type {
    pub fn ptr(self) -> Self {
        Self::Ptr(Rc::new(self))
    }

    /// Without `const` and `volatile`
    pub fn plain(&self) -> &Self {
        match self {
            Self::Volatile(inside) | Self::Const(inside) => inside.plain(),
            other => other
        }
    }

    pub fn is_volatile(&self) -> bool {
        match self {
            Self::Const(inside) => inside.is_volatile(),
            other => matches!(other, Self::Volatile(_))
        }
    }

    /// An array is when its elements are
    pub fn is_const(&self) -> bool {
        match self {
            Self::Array(of, _) => of.is_const(),
            other => matches!(other, Self::Const(_))
        }
    }

    /// Neither the program nor the machine modifies it
    pub fn never_changes(&self) -> bool {
        match self {
            Self::Array(of, _) => of.never_changes(),
            other => other.is_const() && !other.is_volatile()
        }
    }

    pub fn constant(self) -> Self {
        match self {
            Self::Array(of, len) => Self::Array(Rc::new((*of).clone().constant()), len),
            Self::Func(_) | Self::Const(_) => self,
            other => Self::Const(Rc::new(other))
        }
    }

    pub fn volatile(self) -> Self {
        match self {
            Self::Array(of, len) => Self::Array(Rc::new((*of).clone().volatile()), len),
            Self::Void | Self::Func(_) | Self::Volatile(_) => self,
            Self::Const(inside) => (*inside).clone().volatile().constant(),
            other => Self::Volatile(Rc::new(other))
        }
    }

    pub fn is_integer(&self) -> bool {
        matches!(self.plain(), Self::Int { .. } | Self::Bool)
    }

    pub fn is_scalar(&self) -> bool {
        self.is_integer() || matches!(self.plain(), Self::Ptr(_))
    }

    pub fn is_signed(&self) -> bool {
        matches!(self.plain(), Self::Int { signed: true, .. })
    }

    /// The width of a scalar
    pub fn width(&self) -> Width {
        match self.plain() {
            Self::Bool | Self::Int { bytes: 1, .. } | Self::Void => Width::B,
            Self::Int { bytes: 4, .. } => Width::L,
            _ => Width::W
        }
    }
}

#[derive(Clone, Debug)]
pub struct Member {
    /// Empty for a nested anonymous struct or union
    pub name: Rc<str>,
    pub ty: Type,
    pub offset: u16
}

#[derive(Clone, Debug)]
pub struct Struct {
    pub name: Rc<str>,
    pub is_union: bool,
    /// `None` while it is only declared
    pub members: Option<Vec<Member>>,
    pub size: u16
}

#[derive(Clone, Debug, Default)]
pub struct Structs(pub Vec<Struct>);

impl Structs {
    /// `None` when the type is not complete, or too big for the memory
    pub fn size_of(&self, ty: &Type) -> Option<u16> {
        match ty {
            Type::Volatile(inside) | Type::Const(inside) => self.size_of(inside),
            Type::Void | Type::Func(_) => None,
            Type::Bool => Some(1),
            Type::Int { bytes, .. } => Some(*bytes as u16),
            Type::Ptr(_) => Some(2),
            Type::Array(of, len) => self.size_of(of)?.checked_mul(len.as_ref().copied()?),
            Type::Struct(id) => {
                let s = &self.0[*id];
                s.members.as_ref().map(|_| s.size)
            }
        }
    }

    /// The member of that name, those of the anonymous ones included
    pub fn member(&self, id: usize, name: &str) -> Option<(Type, u16)> {
        for member in self.0[id].members.as_ref()? {
            if &*member.name == name {
                return Some((member.ty.clone(), member.offset));
            }
            if member.name.is_empty()
                && let Type::Struct(inner) = member.ty.plain()
                && let Some((ty, offset)) = self.member(*inner, name)
            {
                return Some((ty, member.offset + offset));
            }
        }
        None
    }

    /// The type as C writes it, for the messages
    pub fn show(&self, ty: &Type) -> String {
        match ty {
            Type::Volatile(inside) => format!("volatile {}", self.show(inside)),
            Type::Const(inside) if matches!(inside.plain(), Type::Ptr(_)) => {
                format!("{}const", self.show(inside))
            },
            Type::Const(inside) => format!("const {}", self.show(inside)),
            Type::Void => "void".into(),
            Type::Bool => "_Bool".into(),
            Type::Int { bytes, signed } => {
                match (bytes, signed) {
                    (1, false) => "unsigned char",
                    (1, true) => "signed char",
                    (4, false) => "unsigned long",
                    (4, true) => "long",
                    (_, false) => "unsigned int",
                    (_, true) => "int"
                }
                .into()
            },
            Type::Ptr(to) => {
                match &**to {
                    Type::Func(f) => format!("{} (*)({})", self.show(&f.ret), self.params(f)),
                    Type::Array(of, _) => format!("{} (*)[]", self.show(of)),
                    other => format!("{} *", self.show(other))
                }
            },
            Type::Array(of, len) => {
                format!(
                    "{}[{}]",
                    self.show(of),
                    len.map_or(String::new(), |l| l.to_string())
                )
            },
            Type::Struct(id) => {
                let s = &self.0[*id];
                format!("{} {}", if s.is_union { "union" } else { "struct" }, s.name)
            },
            Type::Func(f) => format!("{}({})", self.show(&f.ret), self.params(f))
        }
    }

    fn params(&self, f: &FuncType) -> String {
        f.params
            .iter()
            .map(|p| self.show(&p.ty))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

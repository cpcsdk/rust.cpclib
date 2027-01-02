//! Building of the expressions. Constants are folded here, and this is where the
//! 16-bit computations C asks for become 8-bit ones when nobody can tell.

use crate::ir::ExprKind::*;
use crate::ir::{BinOp, CmpOp, Expr, ExprKind, Width};

fn new(width: Width, kind: ExprKind) -> Expr {
    Expr { width, kind }
}

fn boxed(e: Expr) -> Box<Expr> {
    Box::new(e)
}

pub fn constant(width: Width, value: i64) -> Expr {
    new(
        width,
        Const(match width {
            Width::B => value as u8 as u16,
            Width::W => value as u16
        })
    )
}

pub fn addr(sym: crate::ir::Sym) -> Expr {
    new(Width::W, Addr(sym, 0))
}

pub fn load(width: Width, address: Expr) -> Expr {
    new(width, Load(boxed(address)))
}

pub fn volatile_load(width: Width, address: Expr) -> Expr {
    new(width, Volatile(boxed(load(width, address))))
}

pub fn assign(address: Expr, value: Expr) -> Expr {
    new(value.width, Assign(boxed(address), boxed(value)))
}

/// Copy `len` bytes, more than 0
pub fn copy(to: Expr, from: Expr, len: u16) -> Expr {
    new(
        Width::W,
        Copy {
            to: boxed(to),
            from: boxed(from),
            len
        }
    )
}

pub fn comma(a: Expr, b: Expr) -> Expr {
    if a.is_pure() {
        return b;
    }
    new(b.width, Comma(boxed(a), boxed(b)))
}

pub fn cond(c: Expr, a: Expr, b: Expr) -> Expr {
    match c.kind {
        Const(0) => b,
        Const(_) => a,
        _ => new(a.width, Cond(boxed(c), boxed(a), boxed(b)))
    }
}

impl Expr {
    pub fn as_const(&self) -> Option<u16> {
        match self.kind {
            Const(value) => Some(value),
            _ => None
        }
    }

    /// Evaluating it, or not, makes no difference
    pub fn is_pure(&self) -> bool {
        match &self.kind {
            Const(_) | Addr(..) => true,
            Assign(..) | Copy { .. } | Call(_) | Volatile(_) => false,
            Load(a) | Neg(a) | Not(a) | SExt(a) | ZExt(a) | Trunc(a) | LNot(a) => a.is_pure(),
            Bin(_, a, b) | Cmp { a, b, .. } | And(a, b) | Or(a, b) | Comma(a, b) => {
                a.is_pure() && b.is_pure()
            },
            Cond(a, b, c) => a.is_pure() && b.is_pure() && c.is_pure()
        }
    }

    /// The same ones as [`Self::children`]
    pub fn children_mut(&mut self) -> Vec<&mut Expr> {
        match &mut self.kind {
            Const(_) | Addr(..) => vec![],
            Load(a) | Volatile(a) | Neg(a) | Not(a) | SExt(a) | ZExt(a) | Trunc(a) | LNot(a) => {
                vec![&mut **a]
            },
            Bin(_, a, b)
            | Cmp { a, b, .. }
            | And(a, b)
            | Or(a, b)
            | Assign(a, b)
            | Copy { to: a, from: b, .. }
            | Comma(a, b) => {
                vec![&mut **a, &mut **b]
            },
            Cond(a, b, c) => vec![&mut **a, &mut **b, &mut **c],
            Call(call) => {
                let mut all: Vec<&mut Expr> = call.args.iter_mut().map(|(e, _)| e).collect();
                if let crate::ir::Callee::Ptr(target) = &mut call.callee {
                    all.push(&mut **target);
                }
                all
            }
        }
    }

    /// The expressions it is made of
    pub fn children(&self) -> Vec<&Expr> {
        match &self.kind {
            Const(_) | Addr(..) => vec![],
            Load(a) | Volatile(a) | Neg(a) | Not(a) | SExt(a) | ZExt(a) | Trunc(a) | LNot(a) => {
                vec![&**a]
            },
            Bin(_, a, b)
            | Cmp { a, b, .. }
            | And(a, b)
            | Or(a, b)
            | Assign(a, b)
            | Copy { to: a, from: b, .. }
            | Comma(a, b) => vec![&**a, &**b],
            Cond(a, b, c) => vec![&**a, &**b, &**c],
            Call(call) => {
                let mut all: Vec<&Expr> = call.args.iter().map(|(e, _)| e).collect();
                if let crate::ir::Callee::Ptr(target) = &call.callee {
                    all.push(&**target);
                }
                all
            }
        }
    }

    /// Calls `f` on it and on everything below
    pub fn visit(&self, f: &mut impl FnMut(&Expr)) {
        f(self);
        for child in self.children() {
            child.visit(f);
        }
    }
}

/// Whether a word is certainly less than 256
pub(crate) fn fits_u8(e: &Expr) -> bool {
    if e.width == Width::B {
        return false;
    }
    match &e.kind {
        Const(v) => *v < 256,
        ZExt(_) => true,
        // one of the two is enough
        Bin(BinOp::And, a, b) => fits_u8(a) || fits_u8(b),
        Bin(BinOp::Or | BinOp::Xor | BinOp::Div { .. } | BinOp::Mod { .. }, a, b) => {
            fits_u8(a) && fits_u8(b)
        },
        Bin(BinOp::Shr { .. }, a, _) => fits_u8(a),
        Cond(_, a, b) => fits_u8(a) && fits_u8(b),
        _ => false
    }
}

/// A byte that gives the same word once extended with zeros, when it is certain
/// that there is one
fn as_u8(e: &Expr) -> Option<Expr> {
    // it is known before anything is built: to try, and fail, at each level would
    // take an exponential time
    fits_u8(e).then(|| {
        let byte = |e: &Expr| trunc(e.clone());
        match &e.kind {
            Const(v) => constant(Width::B, *v as i64),
            ZExt(inner) => (**inner).clone(),
            Bin(BinOp::Div { .. }, a, b) => bin(BinOp::Div { signed: false }, byte(a), byte(b)),
            Bin(BinOp::Mod { .. }, a, b) => bin(BinOp::Mod { signed: false }, byte(a), byte(b)),
            Bin(BinOp::Shr { .. }, a, b) => {
                bin(BinOp::Shr { signed: false }, byte(a), (**b).clone())
            },
            Bin(op, a, b) => bin(*op, byte(a), byte(b)),
            Cond(c, a, b) => cond((**c).clone(), byte(a), byte(b)),
            _ => unreachable!("see `fits_u8`")
        }
    })
}

/// A byte that gives the same word once its sign extended
fn as_i8(e: &Expr) -> Option<Expr> {
    match &e.kind {
        Const(v) if (-128..128).contains(&(*v as i16)) => Some(constant(Width::B, *v as i64)),
        SExt(inner) => Some((**inner).clone()),
        _ => None
    }
}

/// The low byte of a word
pub fn trunc(e: Expr) -> Expr {
    if e.width == Width::B {
        return e;
    }
    if let Some(byte) = as_u8(&e) {
        return byte;
    }
    match e.kind {
        Const(v) => constant(Width::B, v as i64),
        ZExt(a) | SExt(a) => *a,
        // the low byte comes first in memory
        Load(a) => new(Width::B, Load(a)),
        Bin(
            op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::And | BinOp::Or | BinOp::Xor),
            a,
            b
        ) => bin(op, trunc(*a), trunc(*b)),
        Bin(BinOp::Shl, a, b) => bin(BinOp::Shl, trunc(*a), *b),
        Neg(a) => neg(trunc(*a)),
        Not(a) => not(trunc(*a)),
        Cond(c, a, b) => new(Width::B, Cond(c, boxed(trunc(*a)), boxed(trunc(*b)))),
        Comma(a, b) => new(Width::B, Comma(a, boxed(trunc(*b)))),
        kind => new(Width::B, Trunc(boxed(new(Width::W, kind))))
    }
}

pub fn extend(e: Expr, signed: bool) -> Expr {
    match (&e.kind, signed) {
        _ if e.width == Width::W => e,
        (Const(v), false) => constant(Width::W, *v as i64),
        (Const(v), true) => constant(Width::W, *v as u8 as i8 as i64),
        // 0 or 1
        (Cmp { .. } | And(..) | Or(..) | LNot(_), _) | (_, false) => new(Width::W, ZExt(boxed(e))),
        _ => new(Width::W, SExt(boxed(e)))
    }
}

pub fn neg(e: Expr) -> Expr {
    match e.kind {
        Const(v) => constant(e.width, -(v as i64)),
        _ => new(e.width, Neg(boxed(e)))
    }
}

pub fn not(e: Expr) -> Expr {
    match e.kind {
        Const(v) => constant(e.width, !(v as i64)),
        _ => new(e.width, Not(boxed(e)))
    }
}

/// `None` for a division by 0
pub(crate) fn fold(op: BinOp, width: Width, a: u16, b: u16) -> Option<i64> {
    let signed = |v: u16| {
        match width {
            Width::B => v as u8 as i8 as i64,
            Width::W => v as i16 as i64
        }
    };
    let (ua, ub, sa, sb) = (a as i64, b as i64, signed(a), signed(b));
    Some(match op {
        BinOp::Add => ua + ub,
        BinOp::Sub => ua - ub,
        BinOp::Mul => ua * ub,
        BinOp::And => ua & ub,
        BinOp::Or => ua | ub,
        BinOp::Xor => ua ^ ub,
        BinOp::Div { .. } | BinOp::Mod { .. } if ub == 0 => return None,
        BinOp::Div { signed: true } => sa / sb,
        BinOp::Div { signed: false } => ua / ub,
        BinOp::Mod { signed: true } => sa % sb,
        BinOp::Mod { signed: false } => ua % ub,
        BinOp::Shl => ua << ub.min(16),
        BinOp::Shr { signed: true } => sa >> ub.min(16),
        BinOp::Shr { signed: false } => ua >> ub.min(16)
    })
}

/// Both operands have the same width, except for the shifts
pub fn bin(op: BinOp, a: Expr, b: Expr) -> Expr {
    use BinOp::*;
    let width = a.width;
    let ones = constant(width, -1).as_const().unwrap();
    // without a sign when there cannot be one
    let op = match op {
        Div { signed: true } if as_u8(&a).is_some() && as_u8(&b).is_some() => Div { signed: false },
        Mod { signed: true } if as_u8(&a).is_some() && as_u8(&b).is_some() => Mod { signed: false },
        Shr { signed: true } if as_u8(&a).is_some() => Shr { signed: false },
        op => op
    };

    if let (Some(x), Some(y)) = (a.as_const(), b.as_const())
        && let Some(value) = fold(op, width, x, y)
    {
        return constant(width, value);
    }
    // the distance between two elements of a table
    if let (Sub, Addr(x, from), Addr(y, to)) = (op, &a.kind, &b.kind)
        && x == y
    {
        return constant(width, *from as i64 - *to as i64);
    }
    // the constant to the right
    if matches!(op, Add | Mul | And | Or | Xor)
        && (a.as_const().is_some() || (matches!(a.kind, Addr(..)) && b.as_const().is_none()))
        && !matches!(b.kind, Addr(..))
    {
        return bin_ordered(op, b, a, ones);
    }
    bin_ordered(op, a, b, ones)
}

fn bin_ordered(op: BinOp, a: Expr, b: Expr, ones: u16) -> Expr {
    use BinOp::*;
    let width = a.width;
    let Some(value) = b.as_const()
    else {
        // (x + 2) + table: the addition is made by the assembler
        if op == Add
            && matches!(b.kind, Addr(..))
            && let Bin(Add, x, y) = &a.kind
            && y.as_const().is_some()
        {
            return bin(Add, (**x).clone(), bin(Add, b, (**y).clone()));
        }
        return new(width, Bin(op, boxed(a), boxed(b)));
    };
    match (op, value) {
        (Add | Sub | Or | Xor | Shl | Shr { .. }, 0) => return a,
        (Mul | Div { .. }, 1) => return a,
        (And, v) if v == ones => return a,
        (Mul | And, 0) if a.is_pure() => return constant(width, 0),
        (Sub, v) => return bin(Add, a, constant(width, -(v as i64))),
        (Mul, v) if v.is_power_of_two() => {
            return bin(Shl, a, constant(Width::B, v.trailing_zeros() as i64));
        },
        (Div { signed: false }, v) if v.is_power_of_two() => {
            return bin(
                Shr { signed: false },
                a,
                constant(Width::B, v.trailing_zeros() as i64)
            );
        },
        (Mod { signed: false }, v) if v.is_power_of_two() => {
            return bin(And, a, constant(width, v as i64 - 1));
        },
        _ => {}
    }
    match (op, a.kind) {
        (Add, Addr(sym, offset)) => new(width, Addr(sym, offset + value as i16 as i32)),
        (Add, Bin(Add, x, y)) if y.as_const().is_some() || matches!(y.kind, Addr(..)) => {
            bin(Add, *x, bin(Add, *y, b))
        },
        // (x + 1) * 4, the index of a table
        (Shl, Bin(Add, x, y)) if y.as_const().is_some() => {
            bin(Add, bin(Shl, *x, b.clone()), bin(Shl, *y, b))
        },
        (op, kind) => new(width, Bin(op, boxed(new(width, kind)), boxed(b)))
    }
}

/// The result is a byte, 0 or 1
pub fn cmp(op: CmpOp, signed: bool, a: Expr, b: Expr) -> Expr {
    if let (Some(x), Some(y)) = (a.as_const(), b.as_const()) {
        let key = |v: u16| {
            match (signed, a.width) {
                (false, _) => v as i32,
                (true, Width::W) => v as i16 as i32,
                (true, Width::B) => v as u8 as i8 as i32
            }
        };
        let (x, y) = (key(x), key(y));
        return constant(
            Width::B,
            match op {
                CmpOp::Eq => x == y,
                CmpOp::Ne => x != y,
                CmpOp::Lt => x < y,
                CmpOp::Le => x <= y,
                CmpOp::Gt => x > y,
                CmpOp::Ge => x >= y
            } as i64
        );
    }
    if a.as_const().is_some() {
        return cmp(op.swapped(), signed, b, a);
    }
    let (a, b, signed) = if a.width == Width::W {
        // 0..255 is ordered in the same way with and without a sign
        if let (Some(a), Some(b)) = (as_u8(&a), as_u8(&b)) {
            (a, b, false)
        }
        // -128..127 is ordered as its bytes are, whatever the kind of comparison
        else if let (Some(a), Some(b)) = (as_i8(&a), as_i8(&b)) {
            (a, b, signed)
        }
        else {
            (a, b, signed)
        }
    }
    else {
        (a, b, signed)
    };
    new(
        Width::B,
        Cmp {
            op,
            signed,
            a: boxed(a),
            b: boxed(b)
        }
    )
}

/// The expression as a condition: only whether it is 0 matters
pub fn truth(e: Expr) -> Expr {
    match e.kind {
        Const(v) => constant(Width::B, (v != 0) as i64),
        // nothing is at the address 0
        Addr(..) => constant(Width::B, 1),
        ZExt(a) | SExt(a) => truth(*a),
        Cmp { .. } | And(..) | Or(..) | LNot(_) => e,
        _ => {
            match as_u8(&e) {
                Some(byte) => byte,
                None => e
            }
        },
    }
}

/// [`truth`] as 0 or 1
pub fn boolean(e: Expr) -> Expr {
    let e = truth(e);
    match e.kind {
        Const(_) | Cmp { .. } | And(..) | Or(..) | LNot(_) => e,
        _ => {
            let zero = constant(e.width, 0);
            cmp(CmpOp::Ne, false, e, zero)
        }
    }
}

pub fn lnot(e: Expr) -> Expr {
    let e = truth(e);
    match e.kind {
        Const(v) => constant(Width::B, (v == 0) as i64),
        Cmp { op, signed, a, b } => {
            new(
                Width::B,
                Cmp {
                    op: op.inverse(),
                    signed,
                    a,
                    b
                }
            )
        },
        LNot(a) => boolean(*a),
        _ => new(Width::B, LNot(boxed(e)))
    }
}

pub fn land(a: Expr, b: Expr) -> Expr {
    let (a, b) = (truth(a), truth(b));
    match (a.as_const(), b.as_const()) {
        (Some(0), _) => constant(Width::B, 0),
        (Some(_), _) => boolean(b),
        (_, Some(v)) if v != 0 => boolean(a),
        _ => new(Width::B, And(boxed(a), boxed(b)))
    }
}

pub fn lor(a: Expr, b: Expr) -> Expr {
    let (a, b) = (truth(a), truth(b));
    match (a.as_const(), b.as_const()) {
        (Some(0), _) => boolean(b),
        (Some(_), _) => constant(Width::B, 1),
        (_, Some(0)) => boolean(a),
        _ => new(Width::B, Or(boxed(a), boxed(b)))
    }
}

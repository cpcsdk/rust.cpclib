//! Building of the expressions. Constants are folded here, and this is where the
//! computations become narrower than what C asks for when nobody can tell.

use crate::ir::ExprKind::*;
use crate::ir::{BinOp, CmpOp, Expr, ExprKind, Width};

fn new(width: Width, kind: ExprKind) -> Expr {
    Expr { width, kind }
}

fn boxed(e: Expr) -> Box<Expr> {
    Box::new(e)
}

pub fn constant(width: Width, value: i64) -> Expr {
    new(width, Const(value as u32 & width.biggest()))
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
            len,
            fast: false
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
    pub fn as_const(&self) -> Option<u32> {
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

/// Whether the bits that `to` cannot hold are certainly 0
pub(crate) fn fits(e: &Expr, to: Width) -> bool {
    if e.width <= to {
        return false;
    }
    match &e.kind {
        Const(v) => *v <= to.biggest(),
        ZExt(a) => a.width <= to || fits(a, to),
        // one of the two is enough
        Bin(BinOp::And, a, b) => fits(a, to) || fits(b, to),
        Bin(BinOp::Mod { signed: false }, _, b) if fits(b, to) => true,
        Bin(BinOp::Or | BinOp::Xor | BinOp::Div { .. } | BinOp::Mod { .. }, a, b) => {
            fits(a, to) && fits(b, to)
        },
        Bin(BinOp::Shr { signed }, a, count) => fits(a, to) || (!signed && drops(e, count, to)),
        Cond(_, a, b) => fits(a, to) && fits(b, to),
        _ => false
    }
}

/// A number that the value, without its sign, never exceeds
fn most(e: &Expr) -> u64 {
    let any = e.width.biggest() as u64;
    let half = any / 2;
    let computed = match &e.kind {
        Const(v) => *v as u64,
        ZExt(a) => most(a),
        Cmp { .. } | And(..) | Or(..) | LNot(_) => 1,
        Cond(_, a, b) => most(a).max(most(b)),
        Bin(BinOp::Add, a, b) => most(a) + most(b),
        Bin(BinOp::Mul, a, b) => most(a).saturating_mul(most(b)),
        Bin(BinOp::And, a, b) => most(a).min(most(b)),
        Bin(BinOp::Or | BinOp::Xor, a, b) => (most(a).max(most(b)) + 1).next_power_of_two() - 1,
        Bin(BinOp::Div { signed }, a, b) if !signed || most(a).max(most(b)) <= half => {
            most(a) / b.as_const().map_or(1, |b| b.max(1) as u64)
        },
        Bin(BinOp::Mod { signed }, a, b) if !signed || most(a).max(most(b)) <= half => {
            match b.as_const() {
                Some(b) if b != 0 => most(a).min(b as u64 - 1),
                _ => most(a)
            }
        },
        Bin(BinOp::Shr { signed }, a, count) if !signed || most(a) <= half => {
            most(a) >> count.as_const().unwrap_or(0).min(63)
        },
        _ => any
    };
    // what overflows may be anything
    if computed > any { any } else { computed }
}

/// Whether a shift to the right only leaves what `to` can hold
fn drops(e: &Expr, count: &Expr, to: Width) -> bool {
    count
        .as_const()
        .is_some_and(|count| count + to.bits() >= e.width.bits())
}

/// The narrower computation that gives the same number once extended with zeros,
/// when it is certain that there is one
fn as_unsigned(e: &Expr, to: Width) -> Option<Expr> {
    // it is known before anything is built: to try, and fail, at each level would
    // take an exponential time
    fits(e, to).then(|| {
        let low = |e: &Expr| narrow(e.clone(), to);
        let cut = || new(to, Trunc(boxed(e.clone())));
        match &e.kind {
            Const(v) => constant(to, *v as i64),
            ZExt(inner) => resize((**inner).clone(), to, false),
            Bin(BinOp::Div { .. }, a, b) => bin(BinOp::Div { signed: false }, low(a), low(b)),
            Bin(BinOp::Mod { .. }, a, b) if fits(a, to) => {
                bin(BinOp::Mod { signed: false }, low(a), low(b))
            },
            Bin(BinOp::Mod { .. }, ..) => cut(),
            Bin(BinOp::Shr { .. }, a, b) if fits(a, to) => {
                bin(BinOp::Shr { signed: false }, low(a), (**b).clone())
            },
            Bin(BinOp::Shr { .. }, a, b) => part(a, b, to).unwrap_or_else(cut),
            Bin(op, a, b) => bin(*op, low(a), low(b)),
            Cond(c, a, b) => cond((**c).clone(), low(a), low(b)),
            _ => unreachable!("see `fits`")
        }
    })
}

/// The bytes a shift to the right brings to the bottom, when they can be read alone
fn part(a: &Expr, count: &Expr, to: Width) -> Option<Expr> {
    let Load(from) = &a.kind
    else {
        return None;
    };
    let count = count.as_const()?;
    (count % 8 == 0 && count + to.bits() <= a.width.bits()).then(|| {
        let first = constant(Width::W, count as i64 / 8);
        load(to, bin(BinOp::Add, (**from).clone(), first))
    })
}

/// The narrower computation that gives the same number once its sign extended
fn as_signed(e: &Expr, to: Width) -> Option<Expr> {
    match &e.kind {
        Const(v) => {
            let value = e.width.signed(*v);
            (to.signed(value as u32) == value).then(|| constant(to, value))
        },
        SExt(inner) if inner.width <= to => Some(resize((**inner).clone(), to, true)),
        ZExt(inner) if inner.width < to => Some(resize((**inner).clone(), to, false)),
        _ => None
    }
}

/// The low byte
pub fn trunc(e: Expr) -> Expr {
    narrow(e, Width::B)
}

/// The low bits
fn narrow(e: Expr, to: Width) -> Expr {
    if e.width <= to {
        return e;
    }
    if let Some(low) = as_unsigned(&e, to) {
        return low;
    }
    let from = e.width;
    match e.kind {
        Const(v) => constant(to, v as i64),
        ZExt(a) => resize(*a, to, false),
        SExt(a) => resize(*a, to, true),
        Trunc(a) => narrow(*a, to),
        // the low byte comes first in memory
        Load(a) => new(to, Load(a)),
        Bin(
            op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::And | BinOp::Or | BinOp::Xor),
            a,
            b
        ) => bin(op, narrow(*a, to), narrow(*b, to)),
        Bin(BinOp::Shl, a, b) => bin(BinOp::Shl, narrow(*a, to), *b),
        Bin(BinOp::Shr { signed }, a, b) => {
            part(&a, &b, to).unwrap_or_else(|| {
                let shift = new(from, Bin(BinOp::Shr { signed }, a, b));
                new(to, Trunc(boxed(shift)))
            })
        },
        Neg(a) => neg(narrow(*a, to)),
        Not(a) => not(narrow(*a, to)),
        Cond(c, a, b) => new(to, Cond(c, boxed(narrow(*a, to)), boxed(narrow(*b, to)))),
        Comma(a, b) => new(to, Comma(a, boxed(narrow(*b, to)))),
        kind => new(to, Trunc(boxed(new(from, kind))))
    }
}

/// At least a word
pub fn extend(e: Expr, signed: bool) -> Expr {
    let width = e.width.max(Width::W);
    resize(e, width, signed)
}

/// The same number, or its low bits, with another width. `signed` is for the number
/// as it is.
pub fn resize(e: Expr, to: Width, signed: bool) -> Expr {
    if e.width >= to {
        return narrow(e, to);
    }
    let from = e.width;
    match e.kind {
        Const(v) if signed => constant(to, from.signed(v)),
        Const(v) => constant(to, v as i64),
        ZExt(a) => new(to, ZExt(a)),
        SExt(a) if signed => new(to, SExt(a)),
        // 0 or 1
        Cmp { .. } | And(..) | Or(..) | LNot(_) => new(to, ZExt(boxed(e))),
        _ if signed && !(from > Width::B && fits(&e, Width::B)) => new(to, SExt(boxed(e))),
        _ => new(to, ZExt(boxed(e)))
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
pub(crate) fn fold(op: BinOp, width: Width, a: u32, b: u32) -> Option<i64> {
    let (ua, ub, sa, sb) = (a as i64, b as i64, width.signed(a), width.signed(b));
    Some(match op {
        BinOp::Add => ua + ub,
        BinOp::Sub => ua - ub,
        BinOp::Mul => ua.wrapping_mul(ub),
        BinOp::And => ua & ub,
        BinOp::Or => ua | ub,
        BinOp::Xor => ua ^ ub,
        BinOp::Div { .. } | BinOp::Mod { .. } if ub == 0 => return None,
        BinOp::Div { signed: true } => sa / sb,
        BinOp::Div { signed: false } => ua / ub,
        BinOp::Mod { signed: true } => sa % sb,
        BinOp::Mod { signed: false } => ua % ub,
        BinOp::Shl => ua << ub.min(32),
        BinOp::Shr { signed: true } => sa >> ub.min(32),
        BinOp::Shr { signed: false } => ua >> ub.min(32)
    })
}

/// Both operands have the same width, except for the shifts
pub fn bin(op: BinOp, a: Expr, b: Expr) -> Expr {
    use BinOp::*;
    let width = a.width;
    let ones = constant(width, -1).as_const().unwrap();
    // without a sign when there cannot be one
    let positive = |e: &Expr| most(e) <= width.biggest() as u64 / 2;
    let op = match op {
        Div { signed: true } if positive(&a) && positive(&b) => Div { signed: false },
        Mod { signed: true } if positive(&a) && positive(&b) => Mod { signed: false },
        Shr { signed: true } if positive(&a) => Shr { signed: false },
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

/// On 16 bits when it gives the same number
fn shrunk(e: Expr) -> Expr {
    if e.width == Width::L
        && let Some(word) = as_unsigned(&e, Width::W)
        && !matches!(word.kind, Trunc(_))
    {
        return resize(word, Width::L, false);
    }
    e
}

fn bin_ordered(op: BinOp, a: Expr, b: Expr, ones: u32) -> Expr {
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
        return shrunk(new(width, Bin(op, boxed(a), boxed(b))));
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
        (op, kind) => shrunk(new(width, Bin(op, boxed(new(width, kind)), boxed(b))))
    }
}

/// The result is a byte, 0 or 1
pub fn cmp(op: CmpOp, signed: bool, a: Expr, b: Expr) -> Expr {
    if let (Some(x), Some(y)) = (a.as_const(), b.as_const()) {
        let key = |v: u32| if signed { a.width.signed(v) } else { v as i64 };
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
    if let Some(known) = b.as_const().and_then(|y| out_of_reach(op, signed, &a, y)) {
        return known;
    }
    for to in [Width::B, Width::W] {
        // positive numbers are ordered in the same way with and without a sign
        if let (Some(a), Some(b)) = (as_unsigned(&a, to), as_unsigned(&b, to)) {
            return cmp(op, false, a, b);
        }
        // and the others as their low bits are, whatever the kind of comparison
        if a.width > to
            && let (Some(a), Some(b)) = (as_signed(&a, to), as_signed(&b, to))
        {
            return cmp(op, signed, a, b);
        }
    }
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

/// The result of a comparison with a number that `e` is too narrow to reach
fn out_of_reach(op: CmpOp, signed: bool, e: &Expr, number: u32) -> Option<Expr> {
    let number = if signed {
        e.width.signed(number)
    }
    else {
        number as i64
    };
    let (low, high) = [Width::B, Width::W].into_iter().find_map(|to| {
        let half = to.biggest() as i64 / 2;
        if fits(e, to) {
            Some((0, to.biggest() as i64))
        }
        else if signed && e.width > to && as_signed(e, to).is_some() {
            Some((-half - 1, half))
        }
        else {
            None
        }
    })?;
    if (low..=high).contains(&number) {
        return None;
    }
    let less = number > high;
    let result = match op {
        CmpOp::Eq => false,
        CmpOp::Ne => true,
        CmpOp::Lt | CmpOp::Le => less,
        CmpOp::Gt | CmpOp::Ge => !less
    };
    let result = constant(Width::B, result as i64);
    Some(comma(e.clone(), result))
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
            as_unsigned(&e, Width::B)
                .or_else(|| as_unsigned(&e, Width::W))
                .unwrap_or(e)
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

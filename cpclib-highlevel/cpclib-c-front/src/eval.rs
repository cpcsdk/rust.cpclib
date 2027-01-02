//! Run functions while compiling.
//!
//! The [`ir`](crate::ir) is interpreted, so that the result is the one the CPC
//! would compute. Two things use it: the functions marked `__compile_time`, whose
//! writes become the initial values of the variables, and the calls whose arguments
//! are all known.

use std::collections::HashMap;

use cpclib_c_preproc::Loc;

use crate::build;
use crate::ir::{
    BinOp, Call, Callee, Cell, CmpOp, Data, Expr, ExprKind, Function, Stmt, Sym, Width
};

/// Nested calls
const MAX_DEPTH: usize = 250;

/// Why it is not possible, and where
pub(crate) struct Failure {
    pub loc: Option<Loc>,
    pub message: String
}

type Result<T> = std::result::Result<T, Failure>;

fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(Failure {
        loc: None,
        message: message.into()
    })
}

/// What the evaluation may do with the variables that outlive it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// Only read what never changes
    Constants,
    /// Read and write them: they have their initial value
    All
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Int(u32),
    /// An object, and an offset
    Pointer(usize, i32),
    Function(Sym),
    /// Something that only the assembler knows
    Symbol(Sym, i32)
}

#[derive(Clone, Debug)]
enum Byte {
    Unknown,
    Known(u8),
    /// The first byte of an address, [`Byte::High`] follows
    Low(Value),
    High
}

#[derive(Debug)]
struct Object {
    name: Sym,
    bytes: Vec<Byte>,
    global: bool
}

pub(crate) struct Evaluator<'a> {
    functions: HashMap<Sym, &'a Function>,
    data: HashMap<Sym, &'a Data>,
    access: Access,
    objects: Vec<Object>,
    globals: HashMap<Sym, usize>,
    steps: usize,
    depth: usize,
    line: Option<Loc>
}

/// The variables of a running function
type Frame = HashMap<Sym, usize>;

impl<'a> Evaluator<'a> {
    /// `functions` are those that can be run
    pub fn new(
        functions: impl Iterator<Item = &'a Function>,
        data: impl Iterator<Item = &'a Data>,
        access: Access
    ) -> Self {
        Self {
            functions: functions.map(|f| (f.name.clone(), f)).collect(),
            data: data.map(|d| (d.sym.clone(), d)).collect(),
            access,
            objects: Vec::new(),
            globals: HashMap::new(),
            steps: 0,
            depth: 0,
            line: None
        }
    }

    /// Call a function with integers, for at most `max_steps` operations
    pub fn run(&mut self, name: &Sym, args: &[u32], max_steps: usize) -> Result<Option<u32>> {
        self.steps = max_steps;
        self.depth = 0;
        self.line = None;
        if self.access == Access::Constants {
            self.objects.clear();
            self.globals.clear();
        }
        let args = args.iter().map(|v| Value::Int(*v)).collect();
        match self.function(name, args) {
            Ok(None) => Ok(None),
            Ok(Some(Value::Int(v))) => Ok(Some(v)),
            Ok(Some(_)) => fail("the result is an address"),
            Err(failure) => {
                Err(Failure {
                    loc: failure.loc.or(self.line),
                    ..failure
                })
            },
        }
    }

    /// What is at a constant place, if it is a number that never changes
    pub fn read(&mut self, load: &Expr) -> Option<u32> {
        const MAX_STEPS: usize = 1000;
        self.steps = MAX_STEPS;
        self.int(load, &Frame::new()).ok()
    }

    /// The variables as they are now
    pub fn into_data(self) -> Result<Vec<(Sym, Vec<Cell>)>> {
        let mut all = Vec::new();
        for object in self.objects.iter().filter(|o| o.global) {
            let mut cells = Vec::with_capacity(object.bytes.len());
            for (i, byte) in object.bytes.iter().enumerate() {
                cells.push(match byte {
                    Byte::Known(v) => Cell::Byte(*v),
                    Byte::Low(value) if matches!(object.bytes.get(i + 1), Some(Byte::High)) => {
                        match value {
                            Value::Function(sym) => Cell::Addr(sym.clone(), 0),
                            Value::Symbol(sym, offset) => Cell::Addr(sym.clone(), *offset),
                            Value::Pointer(to, offset) if self.objects[*to].global => {
                                Cell::Addr(self.objects[*to].name.clone(), *offset)
                            },
                            _ => {
                                return fail(format!(
                                    "`{}` has the address of a variable that does not exist any \
                                     more",
                                    object.name
                                ));
                            }
                        }
                    },
                    // a copied struct may have members that were never set
                    Byte::Unknown => Cell::Byte(0),
                    Byte::High if i > 0 && matches!(object.bytes[i - 1], Byte::Low(_)) => {
                        Cell::AddrHigh
                    },
                    _ => return fail(format!("`{}` has a part of an address", object.name))
                });
            }
            all.push((object.name.clone(), cells));
        }
        Ok(all)
    }

    fn step(&mut self) -> Result<()> {
        if self.steps == 0 {
            return fail("this takes too long: does it end?");
        }
        self.steps -= 1;
        Ok(())
    }

    fn object(&mut self, name: Sym, bytes: Vec<Byte>, global: bool) -> usize {
        self.objects.push(Object {
            name,
            bytes,
            global
        });
        self.objects.len() - 1
    }

    fn global(&mut self, sym: &Sym) -> Result<usize> {
        if let Some(i) = self.globals.get(sym) {
            return Ok(*i);
        }
        let data = self.data[sym];
        // what has no value may get it later, from a `__compile_time` function
        if self.access == Access::Constants && !(data.constant && data.cells.is_some()) {
            return fail(format!("`{sym}` may change"));
        }
        // before its content, as it may have its own address
        let object = self.object(sym.clone(), Vec::new(), true);
        self.globals.insert(sym.clone(), object);
        let bytes = match &data.cells {
            None => vec![Byte::Known(0); data.size as usize],
            Some(cells) => {
                cells
                    .iter()
                    .map(|cell| {
                        Ok(match cell {
                            Cell::Byte(b) => Byte::Known(*b),
                            Cell::Addr(to, offset) => {
                                Byte::Low(match self.symbol(to, &Frame::new())? {
                                    Value::Pointer(object, _) => Value::Pointer(object, *offset),
                                    Value::Symbol(sym, _) => Value::Symbol(sym, *offset),
                                    other => other
                                })
                            },
                            Cell::AddrHigh => Byte::High
                        })
                    })
                    .collect::<Result<_>>()?
            },
        };
        self.objects[object].bytes = bytes;
        Ok(object)
    }

    // --------------------------------------------------------- functions

    fn function(&mut self, name: &Sym, args: Vec<Value>) -> Result<Option<Value>> {
        let Some(function) = self.functions.get(name).copied()
        else {
            return fail(format!("`{name}` cannot be run while compiling"));
        };
        if self.depth == MAX_DEPTH {
            return fail(format!("too many nested calls of `{name}`"));
        }
        self.depth += 1;
        let first = self.objects.len();
        let mut frame = Frame::new();
        for local in &function.locals {
            let bytes = vec![Byte::Unknown; local.size as usize];
            let object = self.object(local.sym.clone(), bytes, false);
            frame.insert(local.sym.clone(), object);
        }
        for (param, value) in function.params.iter().zip(args) {
            let to = Value::Pointer(frame[&param.var], 0);
            self.store(&to, param.width, value)?;
        }
        let result = self.body(function, &frame)?;
        // nobody can use them any more
        for object in &mut self.objects[first..] {
            if !object.global {
                object.bytes = Vec::new();
            }
        }
        self.depth -= 1;
        Ok(result)
    }

    fn body(&mut self, function: &Function, frame: &Frame) -> Result<Option<Value>> {
        let labels: HashMap<usize, usize> = function
            .body
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                match s {
                    Stmt::Label(l) => Some((*l, i)),
                    _ => None
                }
            })
            .collect();
        let mut pc = 0;
        while let Some(stmt) = function.body.get(pc) {
            self.step()?;
            pc += 1;
            match stmt {
                Stmt::Line(loc) => self.line = Some(*loc),
                Stmt::Label(_) => {},
                Stmt::Expr(e) => {
                    self.expr(e, frame)?;
                },
                Stmt::Jump(l) => pc = labels[l],
                Stmt::Branch { cond, when, target } => {
                    if self.is_true(cond, frame)? == *when {
                        pc = labels[target];
                    }
                },
                Stmt::Switch {
                    value,
                    cases,
                    default
                } => {
                    let value = self.int(value, frame)?;
                    let target = cases
                        .iter()
                        .find(|(v, _)| *v == value)
                        .map_or(default, |(_, l)| l);
                    pc = labels[target];
                },
                Stmt::Return(None) => return Ok(None),
                Stmt::Return(Some(e)) => return self.expr(e, frame).map(Some),
                Stmt::Copy { to, from, len } => {
                    let (to, from) = (self.symbol(to, frame)?, self.symbol(from, frame)?);
                    self.copy(&to, &from, *len)?;
                },
                Stmt::Asm(_) => return fail("assembly cannot be run while compiling"),
                Stmt::Takeover | Stmt::Release => {
                    return fail("there is no machine to take while compiling");
                },
                Stmt::Wait(_) | Stmt::Timer(_) | Stmt::TimerEnd(_) => {
                    return fail("there is nothing to wait for while compiling");
                }
            }
        }
        match function.ret {
            None => Ok(None),
            Some(_) => fail(format!("`{}` ends without `return`", function.c_name))
        }
    }

    fn call(&mut self, call: &Call, frame: &Frame) -> Result<Value> {
        let name = match &call.callee {
            Callee::Sym(name) => name.clone(),
            Callee::At(_, name) => return fail(format!("`{name}` cannot be run while compiling")),
            Callee::Ptr(e) => {
                match self.expr(e, frame)? {
                    Value::Function(name) => name,
                    _ => return fail("this is not the address of a C function")
                }
            },
        };
        let Some(function) = self.functions.get(&name).copied()
        else {
            return fail(format!("`{name}` cannot be run while compiling"));
        };
        let mut args = Vec::new();
        for param in &function.params {
            let Some((e, _)) = call.args.iter().find(|(_, at)| *at == param.arg)
            else {
                return fail(format!(
                    "`{name}` is called with other arguments than its own"
                ));
            };
            args.push(self.expr(e, frame)?);
        }
        Ok(self.function(&name, args)?.unwrap_or(Value::Int(0)))
    }

    // ------------------------------------------------------------ memory

    fn symbol(&mut self, sym: &Sym, frame: &Frame) -> Result<Value> {
        if let Some(object) = frame.get(sym) {
            return Ok(Value::Pointer(*object, 0));
        }
        if self.functions.contains_key(sym) {
            return Ok(Value::Function(sym.clone()));
        }
        if !self.data.contains_key(sym) {
            return Ok(Value::Symbol(sym.clone(), 0));
        }
        Ok(Value::Pointer(self.global(sym)?, 0))
    }

    fn byte(&mut self, at: &Value, more: i32) -> Result<&mut Byte> {
        match at {
            Value::Pointer(object, offset) => {
                let object = &mut self.objects[*object];
                let size = object.bytes.len();
                let offset = offset + more;
                let found = usize::try_from(offset)
                    .ok()
                    .and_then(|i| object.bytes.get_mut(i));
                match found {
                    Some(byte) => Ok(byte),
                    None => {
                        fail(format!(
                            "the byte {offset} of `{}` does not exist: it has {size}",
                            object.name
                        ))
                    },
                }
            },
            Value::Int(at) => {
                fail(format!(
                    "the memory of the CPC is not known while compiling (address 0x{at:04X})"
                ))
            },
            Value::Function(name) => fail(format!("the code of `{name}` cannot be read")),
            Value::Symbol(name, _) => fail(format!("`{name}` is not known while compiling"))
        }
    }

    fn load(&mut self, at: &Value, width: Width) -> Result<Value> {
        let bytes = (0..width.bytes() as i32)
            .map(|i| Ok(self.byte(at, i)?.clone()))
            .collect::<Result<Vec<_>>>()?;
        if let [Byte::Low(value), Byte::High] = &bytes[..] {
            return Ok(value.clone());
        }
        let mut number = 0;
        for byte in bytes.iter().rev() {
            match byte {
                Byte::Known(v) => number = number << 8 | *v as u32,
                Byte::Unknown => {
                    let Value::Pointer(object, _) = at
                    else {
                        unreachable!("it has bytes")
                    };
                    return fail(format!(
                        "`{}` is read before it has a value",
                        self.objects[*object].name
                    ));
                },
                _ => return fail("only a part of an address is read")
            }
        }
        Ok(Value::Int(number))
    }

    fn copy(&mut self, to: &Value, from: &Value, len: u16) -> Result<()> {
        self.check_writable(to)?;
        for i in 0..len as i32 {
            self.step()?;
            let byte = self.byte(from, i)?.clone();
            *self.byte(to, i)? = byte;
        }
        Ok(())
    }

    fn check_writable(&self, at: &Value) -> Result<()> {
        if let Value::Pointer(object, _) = at
            && self.access == Access::Constants
            && self.objects[*object].global
        {
            return fail("a constant is modified");
        }
        Ok(())
    }

    fn store(&mut self, at: &Value, width: Width, value: Value) -> Result<()> {
        self.check_writable(at)?;
        match value {
            Value::Int(v) => {
                for i in (0..width.bytes() as i32).rev() {
                    *self.byte(at, i)? = Byte::Known((v >> (8 * i)) as u8);
                }
            },
            address if width == Width::W => {
                *self.byte(at, 1)? = Byte::High;
                *self.byte(at, 0)? = Byte::Low(address);
            },
            _ => return fail("only a part of an address is kept")
        }
        Ok(())
    }

    /// Addresses have 16 bits: the one past 32767 bytes is not a negative offset,
    /// unless the object is smaller
    fn normalise(&self, value: Value) -> Value {
        match value {
            Value::Pointer(object, offset) => {
                let offset = offset.rem_euclid(0x10000);
                let size = self.objects[object].bytes.len() as i32;
                Value::Pointer(
                    object,
                    if offset <= size {
                        offset
                    }
                    else {
                        offset as u16 as i16 as i32
                    }
                )
            },
            other => other
        }
    }

    // ------------------------------------------------------- expressions

    fn int(&mut self, e: &Expr, frame: &Frame) -> Result<u32> {
        match self.expr(e, frame)? {
            Value::Int(v) => Ok(v),
            _ => fail("the address of a variable is not known while compiling")
        }
    }

    fn is_true(&mut self, e: &Expr, frame: &Frame) -> Result<bool> {
        // nothing is at the address 0
        Ok(self.expr(e, frame)? != Value::Int(0))
    }

    fn expr(&mut self, e: &Expr, frame: &Frame) -> Result<Value> {
        self.step()?;
        let mask = |v: u32| Value::Int(v & e.width.biggest());
        Ok(match &e.kind {
            ExprKind::Const(v) => Value::Int(*v),
            ExprKind::Addr(sym, offset) => {
                match self.symbol(sym, frame)? {
                    Value::Pointer(object, _) => self.normalise(Value::Pointer(object, *offset)),
                    Value::Symbol(sym, _) => Value::Symbol(sym, *offset),
                    other => other
                }
            },
            ExprKind::Volatile(a) => {
                if matches!(self.access, Access::Constants) {
                    return fail("it is volatile");
                }
                self.expr(a, frame)?
            },
            ExprKind::Load(a) => {
                let at = self.expr(a, frame)?;
                self.load(&at, e.width)?
            },
            ExprKind::Neg(a) => mask(self.int(a, frame)?.wrapping_neg()),
            ExprKind::Not(a) => mask(!self.int(a, frame)?),
            ExprKind::SExt(a) => mask(a.width.signed(self.int(a, frame)?) as u32),
            ExprKind::ZExt(a) => mask(self.int(a, frame)?),
            ExprKind::Trunc(a) => mask(self.int(a, frame)?),
            ExprKind::Bin(op, a, b) => {
                let b = self.expr(b, frame)?;
                let a = self.expr(a, frame)?;
                let result = binary(*op, e.width, a, b)?;
                self.normalise(result)
            },
            ExprKind::Cmp { op, signed, a, b } => {
                let width = a.width;
                let b = self.expr(b, frame)?;
                let a = self.expr(a, frame)?;
                Value::Int(compare(*op, *signed, width, a, b)? as u32)
            },
            ExprKind::And(a, b) => {
                Value::Int((self.is_true(a, frame)? && self.is_true(b, frame)?) as u32)
            },
            ExprKind::Or(a, b) => {
                Value::Int((self.is_true(a, frame)? || self.is_true(b, frame)?) as u32)
            },
            ExprKind::LNot(a) => Value::Int(!self.is_true(a, frame)? as u32),
            ExprKind::Cond(c, a, b) => {
                let chosen = if self.is_true(c, frame)? { a } else { b };
                self.expr(chosen, frame)?
            },
            ExprKind::Assign(to, value) => {
                let value = self.expr(value, frame)?;
                let to = self.expr(to, frame)?;
                self.store(&to, e.width, value.clone())?;
                value
            },
            ExprKind::Call(call) => self.call(call, frame)?,
            ExprKind::Copy { to, from, len, .. } => {
                let (to, from) = (self.expr(to, frame)?, self.expr(from, frame)?);
                self.copy(&to, &from, *len)?;
                to
            },
            ExprKind::Comma(a, b) => {
                self.expr(a, frame)?;
                self.expr(b, frame)?
            }
        })
    }
}

fn binary(op: BinOp, width: Width, a: Value, b: Value) -> Result<Value> {
    Ok(match (op, a, b) {
        (_, Value::Int(a), Value::Int(b)) => {
            match build::fold(op, width, a, b) {
                Some(v) => Value::Int(v as u32 & width.biggest()),
                None => return fail("division by 0")
            }
        },
        (BinOp::Add, Value::Pointer(o, offset), Value::Int(v))
        | (BinOp::Add, Value::Int(v), Value::Pointer(o, offset)) => {
            Value::Pointer(o, offset + v as i16 as i32)
        },
        (BinOp::Sub, Value::Pointer(o, offset), Value::Int(v)) => {
            Value::Pointer(o, offset - v as i16 as i32)
        },
        (BinOp::Add, Value::Symbol(sym, offset), Value::Int(v))
        | (BinOp::Add, Value::Int(v), Value::Symbol(sym, offset)) => {
            Value::Symbol(sym, offset + v as i16 as i32)
        },
        (BinOp::Sub, Value::Symbol(sym, offset), Value::Int(v)) => {
            Value::Symbol(sym, offset - v as i16 as i32)
        },
        (BinOp::Sub, Value::Pointer(a, x), Value::Pointer(b, y)) if a == b => {
            Value::Int((x - y) as u16 as u32)
        },
        _ => return fail("the address of a variable is not known while compiling")
    })
}

fn compare(op: CmpOp, signed: bool, width: Width, a: Value, b: Value) -> Result<bool> {
    let number = |v: u32| if signed { width.signed(v) } else { v as i64 };
    let order = match (&a, &b) {
        (Value::Int(a), Value::Int(b)) => number(*a).cmp(&number(*b)),
        (Value::Pointer(a, x), Value::Pointer(b, y)) if a == b => x.cmp(y),
        _ => {
            return match op {
                CmpOp::Eq | CmpOp::Ne
                    if a == Value::Int(0)
                        || b == Value::Int(0)
                        || matches!(
                            (&a, &b),
                            (Value::Pointer(..), Value::Pointer(..))
                                | (Value::Function(_), Value::Function(_))
                        ) =>
                {
                    Ok((a == b) == (op == CmpOp::Eq))
                },
                _ => fail("these addresses cannot be compared while compiling")
            };
        }
    };
    Ok(match op {
        CmpOp::Eq => order.is_eq(),
        CmpOp::Ne => order.is_ne(),
        CmpOp::Lt => order.is_lt(),
        CmpOp::Le => order.is_le(),
        CmpOp::Gt => order.is_gt(),
        CmpOp::Ge => order.is_ge()
    })
}

/// Replace what `known` has the value of, and simplify what uses them. Says
/// whether something has changed.
pub(crate) fn replace_known(e: &mut Expr, known: &mut impl FnMut(&Expr) -> Option<u32>) -> bool {
    let width = e.width;
    let mut changed = false;
    for child in e.children_mut() {
        changed |= replace_known(child, known);
    }
    if let Some(value) = known(e) {
        *e = build::constant(width, value as i64);
        return true;
    }
    if changed {
        let old = std::mem::replace(e, build::constant(width, 0));
        *e = simplify(old);
    }
    changed
}

/// Build an expression again, as its operands are simpler
pub(crate) fn simplify(e: Expr) -> Expr {
    let width = e.width;
    match e.kind {
        ExprKind::Bin(op, a, b) => build::bin(op, *a, *b),
        ExprKind::Cmp { op, signed, a, b } => build::cmp(op, signed, *a, *b),
        ExprKind::And(a, b) => build::land(*a, *b),
        ExprKind::Or(a, b) => build::lor(*a, *b),
        ExprKind::LNot(a) => build::lnot(*a),
        ExprKind::Neg(a) => build::neg(*a),
        ExprKind::Not(a) => build::not(*a),
        ExprKind::SExt(a) => build::resize(*a, width, true),
        ExprKind::ZExt(a) | ExprKind::Trunc(a) => build::resize(*a, width, false),
        ExprKind::Cond(c, a, b) => build::cond(*c, *a, *b),
        ExprKind::Comma(a, b) => build::comma(*a, *b),
        kind => Expr { width, kind }
    }
}

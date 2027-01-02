//! Calls replaced by the body of the function. The variables of a function are static,
//! so its parameters are only assigned, and its body copied with new variables.

use std::collections::{HashMap, HashSet};

use crate::build;
use crate::eval::simplify;
use crate::ir::{
    ArgLoc, Call, Callee, Expr, ExprKind, Function, Label, Local, Reg, RetLoc, Stmt, Sym, Timer,
    Width
};

/// A function that can be copied
#[derive(Clone, Debug)]
struct Candidate {
    function: Function,
    size: usize,
    /// It still calls something
    calls: bool
}

/// What the program says of a function
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Hints {
    /// It may not be copied, nor receive anything
    pub fixed: bool,
    /// It is `inline`
    pub wanted: bool,
    /// Nothing but direct calls uses it
    pub only_called: bool
}

/// About the size of a call and of its arguments
const SMALL: usize = 12;
/// For what is called once
const SINGLE: usize = 80;
/// For what the user asks for
const WANTED: usize = 1000;
/// What a function can become
const MAX_RESULT: usize = 3000;

pub(crate) fn expressions(stmt: &Stmt) -> Option<&Expr> {
    match stmt {
        Stmt::Expr(e)
        | Stmt::Branch { cond: e, .. }
        | Stmt::Switch { value: e, .. }
        | Stmt::Return(Some(e)) => Some(e),
        _ => None
    }
}

pub(crate) fn expressions_mut(stmt: &mut Stmt) -> Option<&mut Expr> {
    match stmt {
        Stmt::Expr(e)
        | Stmt::Branch { cond: e, .. }
        | Stmt::Switch { value: e, .. }
        | Stmt::Return(Some(e)) => Some(e),
        _ => None
    }
}

fn size_of(body: &[Stmt]) -> usize {
    let mut size = 0;
    for stmt in body {
        match stmt {
            Stmt::Line(_) | Stmt::Label(_) | Stmt::Return(None) => {},
            Stmt::Switch { cases, .. } => size += 2 * cases.len(),
            _ => size += 1
        }
        if let Some(e) = expressions(stmt) {
            e.visit(&mut |e| size += !matches!(e.kind, ExprKind::Const(_)) as usize);
        }
    }
    size
}

/// The functions that some statements call by their names
pub fn called(body: &[Stmt]) -> Vec<Sym> {
    let mut names = Vec::new();
    for e in body.iter().filter_map(expressions) {
        e.visit(&mut |e| {
            if let ExprKind::Call(call) = &e.kind
                && let Callee::Sym(name) = &call.callee
            {
                names.push(name.clone());
            }
        });
    }
    names
}

fn is_recursive(f: &Function) -> bool {
    !f.reenters.is_empty() || f.reenters_by_pointer
}

/// Copy the bodies where they are called. `hints` has one entry by function.
pub(crate) fn inline_calls(functions: &mut [Function], hints: &[Hints]) {
    let mut nb_calls: HashMap<Sym, usize> = HashMap::new();
    for name in functions.iter().flat_map(|f| called(&f.body)) {
        *nb_calls.entry(name).or_default() += 1;
    }
    // the callees first: what is copied is already complete
    let index: HashMap<Sym, usize> = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    let mut order = Vec::new();
    let mut seen = vec![false; functions.len()];
    for root in 0..functions.len() {
        let mut stack = vec![(root, false)];
        while let Some((i, done)) = stack.pop() {
            if done {
                order.push(i);
                continue;
            }
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            stack.push((i, true));
            for name in called(&functions[i].body) {
                if let Some(callee) = index.get(&name)
                    && !seen[*callee]
                {
                    stack.push((*callee, false));
                }
            }
        }
    }

    let mut candidates: HashMap<Sym, Candidate> = HashMap::new();
    for i in order {
        if !hints[i].fixed && !is_recursive(&functions[i]) {
            let escapes = Usage::of(&functions[i].body).escapes;
            Inliner {
                function: &mut functions[i],
                candidates: &candidates,
                escapes,
                count: 0
            }
            .run();
        }
        let f = &functions[i];
        let size = size_of(&f.body);
        let limit = if hints[i].wanted {
            WANTED
        }
        else if hints[i].only_called && nb_calls.get(&f.name) == Some(&1) {
            SINGLE
        }
        else {
            SMALL
        };
        let has_assembly = f.body.iter().any(|s| matches!(s, Stmt::Asm(_)));
        if size <= limit
            && !hints[i].fixed
            && !has_assembly
            && !is_recursive(f)
            && f.interrupt.is_none()
            && f.nops.is_none()
            && f.locals.iter().all(|l| l.size <= 32)
        {
            let mut calls = false;
            for e in f.body.iter().filter_map(expressions) {
                e.visit(&mut |e| calls |= matches!(e.kind, ExprKind::Call(_)));
            }
            candidates.insert(
                f.name.clone(),
                Candidate {
                    function: f.clone(),
                    size,
                    calls
                }
            );
        }
    }
}

struct Inliner<'a> {
    function: &'a mut Function,
    candidates: &'a HashMap<Sym, Candidate>,
    /// The variables of the function that something else may modify, the statement being
    /// changed included
    escapes: HashSet<Sym>,
    /// Copies made
    count: usize
}

/// A copy, ready to be used in the function
struct Copied {
    /// The parameters
    before: Vec<Expr>,
    body: Vec<Stmt>
}

impl Inliner<'_> {
    fn run(&mut self) {
        let mut size = size_of(&self.function.body);
        let mut i = 0;
        // what is copied has already been treated, and is not read again
        while i < self.function.body.len() {
            let Some(mut e) = expressions_mut(&mut self.function.body[i])
                .map(|e| std::mem::replace(e, build::constant(Width::B, 0)))
            else {
                i += 1;
                continue;
            };
            self.in_expression(&mut e, &mut size);
            let mut before = Vec::new();
            self.before_statement(&mut e, true, &mut before, &mut size);
            *expressions_mut(&mut self.function.body[i]).unwrap() = e;
            let n = before.len();
            self.function.body.splice(i..i, before);
            i += n + 1;
        }
    }

    fn candidate(&self, call: &Call, size: usize) -> Option<&Candidate> {
        let Callee::Sym(name) = &call.callee
        else {
            return None;
        };
        let found = self.candidates.get(name)?;
        let f = &found.function;
        let usual = match call.ret {
            None => f.ret.is_none(),
            Some(RetLoc::Reg(Reg::A)) => f.ret == Some(Width::B),
            Some(RetLoc::Reg(Reg::HL)) => f.ret == Some(Width::W),
            Some(RetLoc::Reg(Reg::DEHL)) => f.ret == Some(Width::L),
            _ => false
        };
        // what is in a bank stays there, and what may connect another one, by what it
        // calls, stays out of it
        let place = f.bank == self.function.bank
            || (f.bank.is_none() && (self.function.bank.is_none() || !found.calls));
        (usual && place && call.args.len() == f.params.len() && size + found.size <= MAX_RESULT)
            .then_some(found)
    }

    /// A list of computations and a result: it can be used in an expression
    fn in_expression(&mut self, e: &mut Expr, size: &mut usize) {
        for child in e.children_mut() {
            self.in_expression(child, size);
        }
        let old = std::mem::replace(e, build::constant(Width::B, 0));
        // an argument that is known makes the rest simpler
        *e = simplify(old);
        let ExprKind::Call(call) = &e.kind
        else {
            return;
        };
        let Some(found) = self.candidate(call, *size)
        else {
            return;
        };
        let meaningful: Vec<&Stmt> = found
            .function
            .body
            .iter()
            .filter(|s| !matches!(s, Stmt::Line(_)))
            .collect();
        let Some((Stmt::Return(Some(_)), before)) = meaningful.split_last()
        else {
            return;
        };
        if !before.iter().all(|s| matches!(s, Stmt::Expr(_))) {
            return;
        }
        let found = found.clone();
        *size += found.size;
        let copied = self.copy(found.function, call.args.clone());
        let mut result = None;
        let mut parts = copied.before;
        for stmt in copied.body {
            match stmt {
                Stmt::Expr(e) => parts.push(e),
                Stmt::Return(value) => result = value,
                _ => {}
            }
        }
        let mut value = result.expect("it has been checked");
        for part in parts.into_iter().rev() {
            value = build::comma(part, value);
        }
        *e = value;
    }

    /// What has loops or conditions is done before the statement, where C does not
    /// order the call and the rest. `free` is false when something has to be done
    /// before, or when the call may not happen.
    fn before_statement(
        &mut self,
        e: &mut Expr,
        free: bool,
        before: &mut Vec<Stmt>,
        size: &mut usize
    ) {
        if !free {
            return;
        }
        match &mut e.kind {
            ExprKind::And(a, _) | ExprKind::Or(a, _) | ExprKind::Cond(a, ..) => {
                self.before_statement(a, true, before, size);
            },
            ExprKind::Comma(a, b) => {
                let pure = a.is_pure();
                self.before_statement(a, true, before, size);
                self.before_statement(b, pure, before, size);
            },
            _ => {
                for child in e.children_mut() {
                    self.before_statement(child, true, before, size);
                }
            },
        }
        let ExprKind::Call(call) = &e.kind
        else {
            return;
        };
        let Some(found) = self.candidate(call, *size).cloned()
        else {
            return;
        };
        *size += found.size;
        let width = found.function.ret;
        let copied = self.copy(found.function, call.args.clone());
        before.extend(copied.before.into_iter().map(Stmt::Expr));
        let result = width.map(|width| {
            let name = format!("{}.__result{}", self.function.name, self.count);
            (self.local(name, 2), width)
        });
        let end = self.label();
        for stmt in copied.body {
            match stmt {
                Stmt::Return(value) => {
                    if let Some(value) = value {
                        let (sym, _) = result.as_ref().expect("the function has a result");
                        before.push(Stmt::Expr(build::assign(build::addr(sym.clone()), value)));
                    }
                    before.push(Stmt::Jump(end));
                },
                other => before.push(other)
            }
        }
        before.push(Stmt::Label(end));
        *e = match result {
            Some((sym, width)) => build::load(width, build::addr(sym)),
            None => build::constant(e.width, 0)
        };
    }

    fn label(&mut self) -> Label {
        self.function.nb_labels += 1;
        self.function.nb_labels - 1
    }

    fn local(&mut self, name: String, size: u16) -> Sym {
        let sym: Sym = name.into();
        self.function.locals.push(Local {
            sym: sym.clone(),
            size,
            volatile: false
        });
        sym
    }

    fn copy(&mut self, mut callee: Function, args: Vec<(Expr, ArgLoc)>) -> Copied {
        self.count += 1;
        // `main.i` of `draw` becomes `main.__3_i`
        let prefix = format!("{}.__{}_", self.function.name, self.count);
        let mut names: HashMap<Sym, Sym> = HashMap::new();
        for local in &callee.locals {
            let last = local.sym.rsplit('.').next().unwrap_or(&local.sym);
            let sym = self.local(format!("{prefix}{last}"), local.size);
            self.function.locals.last_mut().unwrap().volatile = local.volatile;
            names.insert(local.sym.clone(), sym);
        }

        let usage = Usage::of(&callee.body);
        let escaping = usage.escapes.iter().filter_map(|sym| names.get(sym));
        self.escapes.extend(escaping.cloned());
        let all_pure = args.iter().all(|(e, _)| e.is_pure());
        let mut values: HashMap<Sym, Expr> = HashMap::new();
        let mut before = Vec::new();
        for (param, (arg, _)) in callee.params.iter().zip(args) {
            let size = param.width.bytes() as i32;
            let fixed = !usage.written.contains(&param.var)
                && usage.reads.get(&param.var).is_none_or(|end| *end <= size)
                && !usage.escapes.contains(&param.var)
                && !callee
                    .locals
                    .iter()
                    .any(|l| l.sym == param.var && l.volatile);
            let simple = match &arg.kind {
                ExprKind::Const(_) | ExprKind::Addr(..) => true,
                // a variable that nothing in the copy can change
                ExprKind::Load(from) => {
                    matches!(&from.kind, ExprKind::Addr(sym, 0)
                        if all_pure
                            && self.function.locals.iter().any(|l| l.sym == *sym && !l.volatile)
                            && !self.escapes.contains(sym))
                },
                _ => false
            };
            if fixed && simple {
                values.insert(param.var.clone(), arg);
            }
            else {
                let var = names[&param.var].clone();
                before.push(build::assign(build::addr(var), arg));
            }
        }

        let labels: Vec<Label> = (0..callee.nb_labels).map(|_| self.label()).collect();
        let place = |l: &mut Label| {
            // the front end has one that is for nobody
            if let Some(new) = labels.get(*l) {
                *l = *new;
            }
        };
        for stmt in &mut callee.body {
            match stmt {
                Stmt::Label(l)
                | Stmt::Jump(l)
                | Stmt::TimerEnd(l)
                | Stmt::Timer(Timer { id: l, .. })
                | Stmt::Branch { target: l, .. } => place(l),
                Stmt::Switch { cases, default, .. } => {
                    cases.iter_mut().for_each(|(_, l)| place(l));
                    place(default);
                },
                Stmt::Copy { to, .. } => {
                    if let Some(new) = names.get(to) {
                        *to = new.clone();
                    }
                },
                _ => {}
            }
            if let Some(e) = expressions_mut(stmt) {
                let old = std::mem::replace(e, build::constant(Width::B, 0));
                *e = rename(old, &names, &values);
            }
        }
        Copied {
            before,
            body: callee.body
        }
    }
}

/// Give the new names, and the values that are known
fn rename(mut e: Expr, names: &HashMap<Sym, Sym>, values: &HashMap<Sym, Expr>) -> Expr {
    if let ExprKind::Load(from) = &e.kind
        && let ExprKind::Addr(sym, offset) = &from.kind
        && let Some(value) = values.get(sym)
    {
        let shift = build::bin(
            crate::ir::BinOp::Shr { signed: false },
            value.clone(),
            build::constant(Width::B, *offset as i64 * 8)
        );
        return build::resize(shift, e.width, false);
    }
    if let ExprKind::Addr(sym, _) = &mut e.kind {
        if let Some(new) = names.get(sym) {
            *sym = new.clone();
        }
        return e;
    }
    for child in e.children_mut() {
        let old = std::mem::replace(child, build::constant(Width::B, 0));
        *child = rename(old, names, values);
    }
    simplify(e)
}

/// How a body uses the variables
#[derive(Default)]
struct Usage {
    written: HashSet<Sym>,
    /// Used in another way than to be read or written
    escapes: HashSet<Sym>,
    /// The bytes that are read, up to this one excluded: a cast may go too far
    reads: HashMap<Sym, i32>
}

impl Usage {
    fn of(body: &[Stmt]) -> Self {
        let mut usage = Self::default();
        for stmt in body {
            if let Some(e) = expressions(stmt) {
                usage.expression(e);
            }
            if let Stmt::Copy { to, .. } = stmt {
                usage.escapes.insert(to.clone());
            }
        }
        usage
    }

    fn expression(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Addr(sym, _) => {
                self.escapes.insert(sym.clone());
            },
            ExprKind::Load(from) => {
                let ExprKind::Addr(sym, offset) = &from.kind
                else {
                    return self.expression(from);
                };
                let end = match e.width {
                    _ if *offset < 0 => i32::MAX,
                    width => offset + width.bytes() as i32
                };
                let known = self.reads.entry(sym.clone()).or_default();
                *known = end.max(*known);
            },
            ExprKind::Assign(to, value) => {
                match &to.kind {
                    ExprKind::Addr(sym, _) => {
                        self.written.insert(sym.clone());
                    },
                    _ => self.expression(to)
                }
                self.expression(value);
            },
            _ => {
                for child in e.children() {
                    self.expression(child);
                }
            },
        }
    }
}

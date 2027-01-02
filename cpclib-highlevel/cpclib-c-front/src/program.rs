//! The checks that need the whole program: who owns the machine, recursion, and
//! what is never used.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use cpclib_c_preproc::{Diagnostic, Loc};

use crate::build;
use crate::eval::{Access, Evaluator, replace_known};
use crate::inline::{Hints, expressions_mut, inline_calls};
use crate::ir::{
    ArgLoc, BinOp, Callee, Cell, Data, Duration, Expr, ExprKind, External, Function, Interrupt,
    Label, Local, Program, Stmt, Sym, Width
};
use crate::types::FuncType;

type Result<T> = std::result::Result<T, Diagnostic>;

#[derive(Clone, Debug)]
pub(crate) enum Target {
    Func(Sym),
    /// By address, to any function of that type
    Pointer(Rc<FuncType>)
}

#[derive(Clone, Debug)]
pub(crate) struct CallSite {
    pub target: Target,
    pub loc: Loc,
    /// Inside a `__bare_metal` block
    pub in_block: bool
}

/// Whether the address of a call by pointer is written in its instruction
fn writes_an_address(function: &Function) -> bool {
    let mut found = false;
    for stmt in &function.body {
        if let Stmt::Expr(e)
        | Stmt::Branch { cond: e, .. }
        | Stmt::Switch { value: e, .. }
        | Stmt::Return(Some(e)) = stmt
        {
            e.visit(&mut |e| {
                if let ExprKind::Call(call) = &e.kind {
                    found |= matches!(call.callee, Callee::Ptr(_)) && !call.is_through_hl();
                }
            });
        }
    }
    found
}

/// A function of the program, defined or not
#[derive(Clone, Debug)]
pub(crate) struct FuncInfo {
    pub name: Sym,
    pub c_name: Rc<str>,
    pub loc: Loc,
    pub ty: Rc<FuncType>,
    pub body: Option<Function>,
    pub calls: Vec<CallSite>,
    /// Where it takes the machine from the firmware
    pub block: Option<Loc>,
    /// It has a fixed address, and something else than a direct call uses it
    pub address_used: bool,
    /// An interrupt and the rest of the program call it: it must not get variables
    pub shared: bool
}

fn function_of(sym: &str) -> &str {
    sym.split_once('.').map_or(sym, |(function, _)| function)
}

fn visit_expressions(body: &[Stmt], f: &mut impl FnMut(&Expr)) {
    for stmt in body {
        match stmt {
            Stmt::Expr(e)
            | Stmt::Branch { cond: e, .. }
            | Stmt::Switch { value: e, .. }
            | Stmt::Return(Some(e)) => e.visit(f),
            _ => {}
        }
    }
}

/// The words of an assembly source: the only way to know what it may refer to
fn words(asm: &str) -> impl Iterator<Item = &str> {
    asm.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
}

/// What a body, or the value of a variable, refers to
fn references(body: &[Stmt], out: &mut Vec<String>) {
    visit_expressions(body, &mut |e| {
        match &e.kind {
            ExprKind::Addr(sym, _) => out.push(sym.to_string()),
            ExprKind::Call(call) => {
                if let Callee::Sym(sym) = &call.callee {
                    out.push(sym.to_string());
                }
            },
            _ => {}
        }
    });
    for stmt in body {
        match stmt {
            Stmt::Copy { to, from, .. } => out.extend([to.to_string(), from.to_string()]),
            Stmt::Asm(text) => out.extend(words(text).map(str::to_owned)),
            _ => {}
        }
    }
}

/// Whether an assembly source has this label
fn defines(asm: &str, name: &str) -> bool {
    asm.lines().any(|line| {
        line.trim_start().strip_prefix(name).is_some_and(|rest| {
            rest.starts_with(':')
                || (!line.starts_with([' ', '\t'])
                    && !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || "_.(".contains(c)))
        })
    })
}

impl FuncInfo {
    /// Its body, when it can be run while compiling
    pub fn runnable(&self) -> Option<&Function> {
        self.body.as_ref().filter(|_| !self.ty.attributes.firmware)
    }

    /// Forget the calls that are not in the body any more
    fn keep_live_calls(&mut self) {
        let Some(body) = &self.body
        else {
            return;
        };
        let mut live = HashSet::new();
        visit_expressions(&body.body, &mut |e| {
            if let ExprKind::Call(call) = &e.kind {
                live.insert(call.site);
            }
        });
        let mut site = 0;
        self.calls.retain(|_| {
            site += 1;
            live.contains(&(site - 1))
        });
        if !body.body.iter().any(|s| matches!(s, Stmt::Takeover)) {
            self.block = None;
        }
    }
}

/// A local variable whose address goes somewhere, and where: reading or writing it
/// is not enough
fn escaping_local(function: &Function) -> Option<(Loc, String)> {
    fn place(e: &Expr, prefix: &str) -> Option<String> {
        match &e.kind {
            ExprKind::Addr(..) => None,
            // an index
            ExprKind::Bin(BinOp::Add | BinOp::Sub, a, b) => {
                place(a, prefix).or_else(|| place(b, prefix))
            },
            _ => value(e, prefix)
        }
    }
    fn value(e: &Expr, prefix: &str) -> Option<String> {
        match &e.kind {
            ExprKind::Const(_) => None,
            ExprKind::Addr(sym, _) => sym.strip_prefix(prefix).map(str::to_owned),
            ExprKind::Load(a) => place(a, prefix),
            ExprKind::Volatile(a) => value(a, prefix),
            ExprKind::Assign(to, v) => place(to, prefix).or_else(|| value(v, prefix)),
            ExprKind::Copy { to, from, .. } => place(to, prefix).or_else(|| place(from, prefix)),
            ExprKind::Neg(a)
            | ExprKind::Not(a)
            | ExprKind::SExt(a)
            | ExprKind::ZExt(a)
            | ExprKind::Trunc(a)
            | ExprKind::LNot(a) => value(a, prefix),
            ExprKind::Bin(_, a, b)
            | ExprKind::Cmp { a, b, .. }
            | ExprKind::And(a, b)
            | ExprKind::Or(a, b)
            | ExprKind::Comma(a, b) => value(a, prefix).or_else(|| value(b, prefix)),
            ExprKind::Cond(a, b, c) => {
                value(a, prefix)
                    .or_else(|| value(b, prefix))
                    .or_else(|| value(c, prefix))
            },
            ExprKind::Call(call) => {
                let target = match &call.callee {
                    Callee::Ptr(e) => value(e, prefix),
                    _ => None
                };
                target.or_else(|| call.args.iter().find_map(|(e, _)| value(e, prefix)))
            }
        }
    }
    let prefix = format!("{}.", function.name);
    let mut line = function.loc;
    for stmt in &function.body {
        let found = match stmt {
            Stmt::Line(loc) => {
                line = *loc;
                None
            },
            Stmt::Expr(e)
            | Stmt::Branch { cond: e, .. }
            | Stmt::Switch { value: e, .. }
            | Stmt::Return(Some(e)) => value(e, &prefix),
            _ => None
        };
        if let Some(name) = found {
            return Some((line, name));
        }
    }
    None
}

/// The variables of a function are saved before a call that may come back to it,
/// and the effects of the arguments on them must not be lost: compute these first.
fn arguments_before_saving(function: &mut Function) {
    fn visit(e: &mut Expr, function: &str, calls: &Reentrant, locals: &mut Vec<Local>) {
        for child in e.children_mut() {
            visit(child, function, calls, locals);
        }
        let ExprKind::Call(call) = &mut e.kind
        else {
            return;
        };
        let reenters = match &call.callee {
            Callee::Sym(name) => calls.names.contains(name),
            Callee::Ptr(_) => calls.by_pointer,
            Callee::At(..) => false
        };
        if !reenters {
            return;
        }
        let mut before = Vec::new();
        let mut keep = |value: &mut Expr| {
            if value.is_pure() {
                return;
            }
            let sym: Sym = format!("{function}.__early{}", locals.len()).into();
            locals.push(Local {
                sym: sym.clone(),
                size: value.width.bytes(),
                volatile: false
            });
            let read = build::load(value.width, build::addr(sym.clone()));
            before.push(build::assign(
                build::addr(sym),
                std::mem::replace(value, read)
            ));
        };
        for (arg, _) in &mut call.args {
            keep(arg);
        }
        if let Callee::Ptr(target) = &mut call.callee {
            keep(target);
        }
        for first in before.into_iter().rev() {
            let call = std::mem::replace(e, build::constant(Width::B, 0));
            *e = build::comma(first, call);
        }
    }
    struct Reentrant {
        names: Vec<Sym>,
        by_pointer: bool
    }
    let calls = Reentrant {
        names: function.reenters.clone(),
        by_pointer: function.reenters_by_pointer
    };
    for stmt in &mut function.body {
        if let Stmt::Expr(e)
        | Stmt::Branch { cond: e, .. }
        | Stmt::Switch { value: e, .. }
        | Stmt::Return(Some(e)) = stmt
        {
            visit(e, &function.name, &calls, &mut function.locals);
        }
    }
}

/// Remove what cannot be executed. Lines of assembly are always kept, with what
/// follows them: they may have labels that other lines of assembly use.
fn remove_unreachable(body: &mut Vec<Stmt>) {
    loop {
        for stmt in body.iter_mut() {
            if let Stmt::Branch { cond, when, target } = stmt
                && let Some(value) = cond.as_const()
            {
                *stmt = if (value != 0) == *when {
                    Stmt::Jump(*target)
                }
                else {
                    Stmt::Label(Label::MAX)
                };
            }
        }
        let mut targets = HashSet::new();
        for stmt in body.iter() {
            match stmt {
                Stmt::Jump(l) | Stmt::Branch { target: l, .. } => {
                    targets.insert(*l);
                },
                Stmt::Switch { cases, default, .. } => {
                    targets.extend(cases.iter().map(|(_, l)| *l));
                    targets.insert(*default);
                },
                _ => {}
            }
        }
        let before = body.len();
        let mut reached = true;
        body.retain(|stmt| {
            match stmt {
                Stmt::Label(l) => {
                    let used = targets.contains(l);
                    reached |= used;
                    return used;
                },
                Stmt::Asm(_) => reached = true,
                _ => {}
            }
            let keep = reached;
            if matches!(stmt, Stmt::Jump(_) | Stmt::Return(_) | Stmt::Switch { .. }) {
                reached = false;
            }
            keep
        });
        // what has gone may have been the only one to use a label
        if body.len() == before {
            break;
        }
    }
}

pub(crate) struct Whole {
    pub functions: Vec<FuncInfo>,
    pub data: Vec<Data>,
    /// The variables that are only declared
    pub declared: Vec<External>,
    pub asm_files: Vec<Rc<str>>,
    /// The texts of these files, as far as they could be read
    pub asm_texts: Vec<String>,
    /// The types of the functions that a pointer of another type may call
    pub converted: Vec<Rc<FuncType>>,
    pub warnings: Vec<Diagnostic>
}

/// The functions that copy bytes, and whether they are fast
const COPIES: [(&str, bool); 2] = [("memcpy", false), ("fast_copy", true)];

fn copies_in(e: &mut Expr, name: &str, fast: bool) {
    for child in e.children_mut() {
        copies_in(child, name, fast);
    }
    let ExprKind::Call(call) = &mut e.kind
    else {
        return;
    };
    if !matches!(&call.callee, Callee::Sym(called) if &**called == name) {
        return;
    }
    if let [(to, _), (from, _), (size, _)] = call.args.as_mut_slice()
        && let ExprKind::Const(len @ 1..=0xFFFF) = size.kind
    {
        e.kind = ExprKind::Copy {
            to: Box::new(to.clone()),
            from: Box::new(from.clone()),
            len: len as u16,
            fast
        };
    }
}

impl Whole {
    fn index(&self) -> HashMap<Sym, usize> {
        self.functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i))
            .collect()
    }

    /// The functions that can be run while compiling
    fn runnable(&self) -> impl Iterator<Item = &Function> {
        self.functions.iter().filter_map(FuncInfo::runnable)
    }

    /// Run the `__compile_time` functions, in the order of the sources
    fn run_compile_time(&mut self) -> Result<()> {
        const MAX_STEPS: usize = 50_000_000;
        let mut evaluator = Evaluator::new(self.runnable(), self.data.iter(), Access::All);
        for f in &self.functions {
            if !f.ty.attributes.compile_time || f.body.is_none() {
                continue;
            }
            evaluator.run(&f.name, &[], MAX_STEPS).map_err(|failure| {
                Diagnostic::new(failure.loc.unwrap_or(f.loc), failure.message)
                    .note(f.loc, format!("`{}` is run while compiling", f.c_name))
            })?;
        }
        let written = evaluator
            .into_data()
            .map_err(|failure| Diagnostic::new(Loc::default(), failure.message))?;
        for (sym, cells) in written {
            if let Some(data) = self.data.iter_mut().find(|d| d.sym == sym) {
                let zero = cells.iter().all(|c| *c == Cell::Byte(0));
                data.cells = (!zero).then_some(cells);
            }
        }
        Ok(())
    }

    /// Replace by its result the call of a function that only depends on its
    /// arguments, when they are known
    fn evaluate_calls(&mut self) {
        /// For one call, and for all of them: this is a help, not a promise
        const MAX_STEPS: usize = 100_000;
        const MAX_FAILURES: usize = 200;
        let mut changes = Vec::new();
        let mut evaluator = Evaluator::new(self.runnable(), self.data.iter(), Access::Constants);
        let mut results: HashMap<(Sym, Vec<u32>), Option<u32>> = HashMap::new();
        let mut failures = 0;
        for (i, f) in self.functions.iter().enumerate() {
            let Some(mut body) = f.body.as_ref().map(|b| b.body.clone())
            else {
                continue;
            };
            let mut known = |e: &Expr| {
                let ExprKind::Call(call) = &e.kind
                else {
                    return None;
                };
                let Callee::Sym(name) = &call.callee
                else {
                    return None;
                };
                // without result, it may be there to wait
                call.ret?;
                let args: Vec<u32> = call
                    .args
                    .iter()
                    .map(|(e, _)| e.as_const())
                    .collect::<Option<_>>()?;
                *results
                    .entry((name.clone(), args.clone()))
                    .or_insert_with(|| {
                        if failures > MAX_FAILURES {
                            return None;
                        }
                        let result = evaluator.run(name, &args, MAX_STEPS).ok().flatten();
                        failures += result.is_none() as usize;
                        result
                    })
            };
            let mut changed = false;
            for stmt in &mut body {
                match stmt {
                    Stmt::Expr(e)
                    | Stmt::Branch { cond: e, .. }
                    | Stmt::Switch { value: e, .. }
                    | Stmt::Return(Some(e)) => changed |= replace_known(e, &mut known),
                    _ => {}
                }
            }
            if changed {
                changes.push((i, body));
            }
        }
        for (i, new) in changes {
            if let Some(body) = &mut self.functions[i].body {
                body.body = new;
            }
        }
    }

    /// The functions whose end is reached without a result. When there is some assembly,
    /// it may have put it where it has to be.
    fn warn_without_return(&mut self) {
        for f in &self.functions {
            let Some(body) = f.body.as_ref().filter(|b| b.ret.is_some())
            else {
                continue;
            };
            let has_assembly = body.body.iter().any(|s| matches!(s, Stmt::Asm(_)));
            let last = body.body.iter().rfind(|s| !matches!(s, Stmt::Line(_)));
            let returns = matches!(
                last,
                Some(Stmt::Return(_) | Stmt::Jump(_) | Stmt::Switch { .. })
            );
            if !returns && !has_assembly && &*f.name != "main" {
                self.warnings.push(Diagnostic::new(
                    f.loc,
                    format!("`{}` may end without `return`", f.c_name)
                ));
            }
        }
    }

    pub fn finish(mut self, evaluate: bool) -> Result<(Program, Vec<Diagnostic>)> {
        let index = self.index();
        let Some(main) = index
            .get("main")
            .map(|i| &self.functions[*i])
            .filter(|f| f.body.is_some())
        else {
            return Err(Diagnostic::new(
                Loc::default(),
                "the program has no function `main`"
            ));
        };
        if !main.ty.params.is_empty() {
            return Err(Diagnostic::new(main.loc, "`main` has no argument on a CPC"));
        }

        // what is never executed needs nothing
        for f in &mut self.functions {
            if let Some(body) = &mut f.body {
                remove_unreachable(&mut body.body);
                f.keep_live_calls();
            }
        }
        self.warn_without_return();
        self.copy_in_place();
        let targets = self.targets(&index);
        self.check_machine(&targets)?;
        self.check_recursion(&targets)?;
        self.check_banks(&targets)?;
        self.check_interrupts(&targets, &index)?;
        self.run_compile_time()?;
        if evaluate {
            self.evaluate_calls();
        }
        for body in self.functions.iter_mut().filter_map(|f| f.body.as_mut()) {
            remove_unreachable(&mut body.body);
        }
        if evaluate {
            self.inline();
        }
        self.copy_in_place();
        for body in self.functions.iter_mut().filter_map(|f| f.body.as_mut()) {
            remove_unreachable(&mut body.body);
            arguments_before_saving(body);
        }
        self.keep_named_variables();
        let warnings = std::mem::take(&mut self.warnings);
        Ok((self.keep_used(&index), warnings))
    }

    /// A copy whose size is known is made of instructions of the processor, and has a known
    /// duration. Unless it is a function of the user.
    fn copy_in_place(&mut self) {
        for (name, fast) in COPIES {
            let is_theirs = self
                .functions
                .iter()
                .any(|f| &*f.name == name && f.body.is_some())
                || self.asm_texts.iter().any(|text| defines(text, name));
            if is_theirs {
                continue;
            }
            for body in self.functions.iter_mut().filter_map(|f| f.body.as_mut()) {
                for e in body.body.iter_mut().filter_map(expressions_mut) {
                    copies_in(e, name, fast);
                }
            }
        }
    }

    /// The variables that some assembly names stay in memory
    fn keep_named_variables(&mut self) {
        let mut assembly: Vec<String> = self.asm_texts.clone();
        for body in self.functions.iter().filter_map(|f| f.body.as_ref()) {
            assembly.extend(body.body.iter().filter_map(|s| {
                match s {
                    Stmt::Asm(text) => Some(text.to_string()),
                    _ => None
                }
            }));
        }
        let named: HashSet<&str> = assembly
            .iter()
            .flat_map(|text| {
                text.split(|c: char| !(c.is_ascii_alphanumeric() || "_.".contains(c)))
                    .filter(|w| w.contains('.'))
            })
            .collect();
        for body in self.functions.iter_mut().filter_map(|f| f.body.as_mut()) {
            for local in &mut body.locals {
                local.volatile |= named.contains(&*local.sym);
            }
        }
    }

    /// Copy the small functions where they are called
    fn inline(&mut self) {
        let mut by_address: HashSet<String> = HashSet::new();
        let mut assembly: Vec<String> = self.asm_texts.clone();
        for body in self.functions.iter().filter_map(|f| f.body.as_ref()) {
            visit_expressions(&body.body, &mut |e| {
                if let ExprKind::Addr(sym, _) = &e.kind {
                    by_address.insert(sym.to_string());
                }
            });
            assembly.extend(body.body.iter().filter_map(|s| {
                match s {
                    Stmt::Asm(text) => Some(text.to_string()),
                    _ => None
                }
            }));
        }
        for cell in self.data.iter().filter_map(|d| d.cells.as_ref()).flatten() {
            if let Cell::Addr(sym, _) = cell {
                by_address.insert(sym.to_string());
            }
        }
        let named: HashSet<&str> = assembly.iter().flat_map(|text| words(text)).collect();
        let (mut functions, mut hints, mut places) = (Vec::new(), Vec::new(), Vec::new());
        for (i, f) in self.functions.iter_mut().enumerate() {
            let Some(body) = f.body.take()
            else {
                continue;
            };
            let in_assembly = named.contains(&*f.name);
            hints.push(Hints {
                // its variables may be used there
                fixed: f.shared
                    || in_assembly
                        && assembly
                            .iter()
                            .any(|text| text.contains(&format!("{}.", f.name))),
                wanted: f.ty.attributes.inline,
                only_called: !in_assembly && !by_address.contains(&*f.name)
            });
            functions.push(body);
            places.push(i);
        }
        inline_calls(&mut functions, &hints);
        for (i, body) in places.into_iter().zip(functions) {
            self.functions[i].body = Some(body);
        }
    }

    /// The functions each call may reach
    fn targets(&self, index: &HashMap<Sym, usize>) -> Vec<Vec<Vec<usize>>> {
        let mut by_address: HashSet<usize> = HashSet::new();
        let mut note = |sym: &Sym| {
            if let Some(i) = index.get(sym) {
                by_address.insert(*i);
            }
        };
        for f in &self.functions {
            if let Some(body) = &f.body {
                visit_expressions(&body.body, &mut |e| {
                    if let ExprKind::Addr(sym, _) = &e.kind {
                        note(sym);
                    }
                });
            }
        }
        for cell in self.data.iter().filter_map(|d| d.cells.as_ref()).flatten() {
            if let Cell::Addr(sym, _) = cell {
                note(sym);
            }
        }
        by_address.extend(
            self.functions
                .iter()
                .enumerate()
                .filter(|(_, f)| f.address_used)
                .map(|(i, _)| i)
        );
        let mut by_address: Vec<usize> = by_address.into_iter().collect();
        by_address.sort_unstable();

        self.functions
            .iter()
            .map(|f| {
                f.calls
                    .iter()
                    .map(|call| {
                        match &call.target {
                            Target::Func(sym) => index.get(sym).copied().into_iter().collect(),
                            Target::Pointer(ty) => {
                                by_address
                                    .iter()
                                    .copied()
                                    .filter(|i| {
                                        let other = &self.functions[*i].ty;
                                        other == ty || self.converted.contains(other)
                                    })
                                    .collect()
                            },
                        }
                    })
                    .collect()
            })
            .collect()
    }

    fn check_machine(&self, targets: &[Vec<Vec<usize>>]) -> Result<()> {
        /// Why a function needs the firmware
        #[derive(Clone)]
        enum Reason {
            Marked,
            TakesOver(Loc),
            Calls(usize, Loc)
        }
        let functions = &self.functions;
        let bare = |i: usize| functions[i].ty.attributes.bare;
        let mut reasons: Vec<Option<Reason>> = functions
            .iter()
            .map(|f| {
                if f.ty.attributes.firmware {
                    Some(Reason::Marked)
                }
                else {
                    f.block.map(Reason::TakesOver)
                }
            })
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for (i, f) in functions.iter().enumerate() {
                if reasons[i].is_some() {
                    continue;
                }
                let found = f.calls.iter().zip(&targets[i]).find_map(|(call, callees)| {
                    let callee = callees.iter().find(|c| reasons[**c].is_some())?;
                    (!call.in_block).then_some(Reason::Calls(*callee, call.loc))
                });
                if found.is_some() {
                    reasons[i] = found;
                    changed = true;
                }
            }
        }

        for (i, f) in functions.iter().enumerate() {
            if let (true, Some(loc)) = (bare(i), f.block) {
                return Err(Diagnostic::new(
                    loc,
                    format!(
                        "`{}` is `__bare`: it already has the machine for itself",
                        f.c_name
                    )
                ));
            }
            for (call, callees) in f.calls.iter().zip(&targets[i]) {
                let in_bare = call.in_block || bare(i);
                for callee in callees {
                    let name = &functions[*callee].c_name;
                    if !in_bare && bare(*callee) {
                        return Err(Diagnostic::new(
                            call.loc,
                            format!("`{name}` is `__bare`, and the firmware is running here")
                        )
                        .note(
                            f.loc,
                            format!(
                                "call it in a `__bare_metal` block, or mark `{}` as `__bare`",
                                f.c_name
                            )
                        ));
                    }
                    if !in_bare {
                        continue;
                    }
                    let Some(mut reason) = reasons[*callee].clone()
                    else {
                        continue;
                    };
                    let mut error = Diagnostic::new(
                        call.loc,
                        format!("`{name}` needs the firmware, which is not running here")
                    );
                    let mut who = *callee;
                    loop {
                        let info = &functions[who];
                        match reason {
                            Reason::Marked => {
                                error = error
                                    .note(info.loc, format!("`{}` is `__firmware`", info.c_name));
                                break;
                            },
                            Reason::TakesOver(loc) => {
                                error = error.note(
                                    loc,
                                    format!(
                                        "`{}` saves the state of the firmware here",
                                        info.c_name
                                    )
                                );
                                break;
                            },
                            Reason::Calls(next, loc) => {
                                error = error.note(
                                    loc,
                                    format!("`{}` calls `{}`", info.c_name, functions[next].c_name)
                                );
                                who = next;
                                reason = reasons[next].clone().expect("it is the reason");
                            }
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn check_recursion(&mut self, targets: &[Vec<Vec<usize>>]) -> Result<()> {
        for i in 0..self.functions.len() {
            // everything that may be running when `i` is called
            let mut callers: HashSet<usize> = HashSet::from([i]);
            let mut changed = true;
            while changed {
                changed = false;
                for (c, calls) in targets.iter().enumerate() {
                    if !callers.contains(&c) && calls.iter().flatten().any(|t| callers.contains(t))
                    {
                        callers.insert(c);
                        changed = true;
                    }
                }
            }
            let calls: Vec<(Target, Loc)> = self.functions[i]
                .calls
                .iter()
                .zip(&targets[i])
                .filter(|(_, callees)| callees.iter().any(|c| callers.contains(c)))
                .map(|(call, _)| (call.target.clone(), call.loc))
                .collect();
            let Some((_, loc)) = calls.first()
            else {
                continue;
            };
            let info = &mut self.functions[i];
            let escape = info.body.as_ref().and_then(escaping_local);
            if let Some((taken, name)) = &escape {
                return Err(Diagnostic::new(
                    *taken,
                    format!(
                        "the address of `{name}` cannot be taken, as `{}` is recursive",
                        info.c_name
                    )
                )
                .note(*loc, "it may call itself here")
                .note(*taken, "local variables are static: make it a global one"));
            }
            let body = info.body.as_mut().expect("it makes calls");
            let size: u32 = body.locals.iter().map(|l| l.size as u32).sum();
            if size > 64 {
                return Err(Diagnostic::new(
                    *loc,
                    format!(
                        "`{}` is recursive, and has {size} bytes of variables to save at each \
                         call; 64 is the maximum",
                        info.c_name
                    )
                ));
            }
            for (target, _) in &calls {
                match target {
                    Target::Func(sym) => body.reenters.push(sym.clone()),
                    Target::Pointer(_) => body.reenters_by_pointer = true
                }
            }
        }
        Ok(())
    }

    /// A bank is only there when it is connected
    fn check_banks(&mut self, targets: &[Vec<Vec<usize>>]) -> Result<()> {
        let data: HashMap<Sym, u8> = self
            .data
            .iter()
            .filter_map(|d| d.bank.map(|bank| (d.sym.clone(), bank)))
            .collect();
        for (i, f) in self.functions.iter().enumerate() {
            let bank = f.ty.attributes.bank;
            for (call, callees) in f.calls.iter().zip(&targets[i]) {
                for callee in callees.iter().map(|c| &self.functions[*c]) {
                    if callee.body.is_some() {
                        continue;
                    }
                    if callee.ty.attributes.bank.is_some() {
                        return Err(Diagnostic::new(
                            call.loc,
                            format!(
                                "`{}` is not written in C: `__bank` cannot place it",
                                callee.c_name
                            )
                        )
                        .note(callee.loc, "here"));
                    }
                    if bank.is_some() && &*callee.c_name == "set_bank" {
                        return Err(Diagnostic::new(
                            call.loc,
                            format!("`{}` is in a bank: it would remove itself", f.c_name)
                        ));
                    }
                }
            }
            let (Some(bank), Some(body)) = (bank, &f.body)
            else {
                continue;
            };
            let mut line = f.loc;
            for stmt in &body.body {
                if let Stmt::Line(loc) = stmt {
                    line = *loc;
                }
                let mut used = Vec::new();
                references(std::slice::from_ref(stmt), &mut used);
                for name in used {
                    if let Some(other) = data.get(name.as_str()).filter(|other| **other != bank) {
                        let c_name = self.data.iter().find(|d| *d.sym == *name);
                        let c_name = c_name.and_then(|d| d.c_name.as_deref());
                        let name = c_name.unwrap_or(&name);
                        return Err(Diagnostic::new(
                            line,
                            format!(
                                "`{name}` is in the bank 0x{other:02X}, and `{}` in the bank \
                                 0x{bank:02X}: only one of them can be there",
                                f.c_name
                            )
                        ));
                    }
                }
            }
        }
        for f in &mut self.functions {
            if let Some(body) = &mut f.body {
                body.bank = f.ty.attributes.bank;
            }
        }
        Ok(())
    }

    /// The variables of a function are static: an interrupt must not use a function
    /// that it may have interrupted
    fn check_interrupts(
        &mut self,
        targets: &[Vec<Vec<usize>>],
        index: &HashMap<Sym, usize>
    ) -> Result<()> {
        // the functions whose name is in some assembly
        let named = |text: &str| -> Vec<usize> {
            words(text)
                .filter_map(|w| index.get(w).copied())
                .filter(|i| !self.functions[*i].ty.attributes.interrupt)
                .collect()
        };
        // what is reached, and the place that does it
        let reach = |roots: Vec<usize>| -> HashMap<usize, Loc> {
            let mut reached: HashMap<usize, Loc> = HashMap::new();
            let mut queue: VecDeque<(usize, Loc)> = roots
                .into_iter()
                .map(|i| (i, self.functions[i].loc))
                .collect();
            while let Some((i, loc)) = queue.pop_front() {
                if reached.contains_key(&i) {
                    continue;
                }
                reached.insert(i, loc);
                let f = &self.functions[i];
                for (call, callees) in f.calls.iter().zip(&targets[i]) {
                    queue.extend(callees.iter().map(|c| (*c, call.loc)));
                }
                for stmt in f.body.iter().flat_map(|b| &b.body) {
                    if let Stmt::Asm(text) = stmt {
                        queue.extend(named(text).into_iter().map(|c| (c, f.loc)));
                    }
                }
            }
            reached
        };
        let handlers: Vec<usize> = (0..self.functions.len())
            .filter(|i| {
                let f = &self.functions[*i];
                f.ty.attributes.interrupt && f.body.is_some()
            })
            .collect();
        if handlers.is_empty() {
            return Ok(());
        }
        let mut roots = vec![index["main"]];
        for text in &self.asm_texts {
            roots.extend(named(text));
        }
        let normal = reach(roots);
        let mut found = Vec::new();
        let mut all_shared = Vec::new();
        for handler in handlers {
            let reached = reach(vec![handler]);
            all_shared.extend(reached.keys().filter(|i| normal.contains_key(i)).copied());
            let mut shared: Vec<usize> = reached
                .keys()
                .copied()
                .filter(|i| normal.contains_key(i))
                .filter(|i| {
                    let f = &self.functions[*i];
                    match &f.body {
                        Some(b) => !b.locals.is_empty() || b.bank.is_some() || writes_an_address(b),
                        // an assembly routine also has the variables of its arguments
                        None => {
                            f.ty.arguments()
                                .iter()
                                .any(|a| matches!(a, ArgLoc::Slot(_)))
                        },
                    }
                })
                .collect();
            shared.sort_unstable();
            if let Some(i) = shared.first() {
                let name = &self.functions[*i].c_name;
                return Err(Diagnostic::new(
                    reached[i],
                    format!(
                        "`{name}` is used by the interrupt `{}` and by the rest of the program",
                        self.functions[handler].c_name
                    )
                )
                .note(
                    normal[i],
                    format!("its variables are static: an interrupt of `{name}` would change them")
                ));
            }
            let saves_index = reached.keys().any(|i| {
                let f = &self.functions[*i];
                let clobbers = &f.ty.attributes.clobbers;
                match &f.body {
                    Some(body) => {
                        // the optimiser uses them in what has an exact duration
                        body.body
                            .iter()
                            .any(|s| uses_index(s) || matches!(s, Stmt::Timer(_)))
                    },
                    None => {
                        clobbers.is_empty()
                            || clobbers
                                .iter()
                                .any(|r| r.to_ascii_lowercase().starts_with('i'))
                    },
                }
            });
            found.push((handler, Interrupt { saves_index }));
        }
        for i in all_shared {
            self.functions[i].shared = true;
        }
        for (i, interrupt) in found {
            self.functions[i].body.as_mut().unwrap().interrupt = Some(interrupt);
        }
        Ok(())
    }

    /// Only what `main` or the assembly may reach
    fn keep_used(self, index: &HashMap<Sym, usize>) -> Program {
        let data_index: HashMap<Sym, usize> = self
            .data
            .iter()
            .enumerate()
            .map(|(i, d)| (d.sym.clone(), i))
            .collect();
        let mut used: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::from(["main".to_owned()]);
        for text in &self.asm_texts {
            queue.extend(words(text).map(str::to_owned));
        }
        let mut externals: Vec<External> = Vec::new();
        while let Some(name) = queue.pop_front() {
            if !used.insert(name.clone()) {
                continue;
            }
            let mut found = Vec::new();
            if let Some(f) = index.get(name.as_str()).map(|i| &self.functions[*i]) {
                match &f.body {
                    Some(body) => references(&body.body, &mut found),
                    // the one of the user comes before the one of the library
                    None if self.asm_texts.iter().any(|text| defines(text, &name)) => {},
                    None => {
                        externals.push(External {
                            name: f.name.clone(),
                            c_name: f.c_name.clone(),
                            loc: f.loc,
                            firmware: f.ty.attributes.firmware
                        });
                    }
                }
            }
            if let Some(d) = data_index.get(name.as_str()).map(|i| &self.data[*i]) {
                for cell in d.cells.iter().flatten() {
                    if let Cell::Addr(sym, _) = cell {
                        found.push(sym.to_string());
                    }
                }
            }
            for name in found {
                let function = function_of(&name).to_owned();
                if function != name {
                    queue.push_back(function);
                }
                queue.push_back(name);
            }
        }

        externals.extend(
            self.declared
                .into_iter()
                .filter(|variable| used.contains(&*variable.name))
        );

        let durations = self
            .functions
            .iter()
            .filter(|f| f.body.is_none())
            // nothing refers to the name of what is at an address
            .filter(|f| used.contains(&*f.name) || f.ty.attributes.at.is_some())
            .filter_map(|f| {
                let attributes = &f.ty.attributes;
                attributes.nops.map(|nops| {
                    Duration {
                        name: f.name.clone(),
                        at: attributes.at,
                        nops,
                        is_trusted: false
                    }
                })
            })
            .collect();
        Program {
            functions: self
                .functions
                .into_iter()
                .filter(|f| used.contains(&*f.name))
                .filter_map(|f| f.body)
                .collect(),
            data: self
                .data
                .into_iter()
                .filter(|d| used.contains(&*d.sym))
                .collect(),
            asm_files: self.asm_files,
            durations,
            externals
        }
    }
}

/// Whether a statement needs IX: it is the case of the runtime routines that multiply
/// and divide 32 bits
fn uses_index(stmt: &Stmt) -> bool {
    let mut found = matches!(stmt, Stmt::Asm(_));
    if let Some(e) = crate::inline::expressions(stmt) {
        e.visit(&mut |e| {
            found |= e.width == Width::L
                && matches!(
                    e.kind,
                    ExprKind::Bin(BinOp::Mul | BinOp::Div { .. } | BinOp::Mod { .. }, ..)
                );
        });
    }
    found
}

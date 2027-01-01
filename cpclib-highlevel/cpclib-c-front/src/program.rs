//! The checks that need the whole program: who owns the machine, recursion, and
//! what is never used.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use cpclib_c_preproc::{Diagnostic, Loc};

use crate::eval::{Access, Evaluator, replace_calls};
use crate::ir::{Call, Callee, Cell, Data, Expr, ExprKind, Function, Label, Program, Stmt, Sym};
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
    /// Variables whose address is taken
    pub address_taken: Option<(Loc, Rc<str>)>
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
    pub asm_files: Vec<Rc<str>>,
    /// The texts of these files, as far as they could be read
    pub asm_texts: Vec<String>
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
        self.functions
            .iter()
            .filter(|f| !f.ty.attributes.firmware)
            .filter_map(|f| f.body.as_ref())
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
        let mut results: HashMap<(Sym, Vec<u16>), Option<u16>> = HashMap::new();
        let mut failures = 0;
        for (i, f) in self.functions.iter().enumerate() {
            let Some(mut body) = f.body.as_ref().map(|b| b.body.clone())
            else {
                continue;
            };
            let mut known = |call: &Call| {
                let Callee::Sym(name) = &call.callee
                else {
                    return None;
                };
                // without result, it may be there to wait
                call.ret?;
                let args: Vec<u16> = call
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
                    | Stmt::Return(Some(e)) => changed |= replace_calls(e, &mut known),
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

    pub fn finish(mut self, evaluate: bool) -> Result<Program> {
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

        let targets = self.targets(&index);
        self.check_machine(&targets)?;
        self.check_recursion(&targets)?;
        self.run_compile_time()?;
        if evaluate {
            self.evaluate_calls();
        }
        for body in self.functions.iter_mut().filter_map(|f| f.body.as_mut()) {
            remove_unreachable(&mut body.body);
        }
        Ok(self.keep_used(&index))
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
                                    .filter(|i| self.functions[*i].ty == *ty)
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
            if let Some((taken, name)) = &info.address_taken {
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
            let size: u16 = body.locals.iter().map(|l| l.size).sum();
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
        let mut externals: Vec<Sym> = Vec::new();
        while let Some(name) = queue.pop_front() {
            if !used.insert(name.clone()) {
                continue;
            }
            let mut found = Vec::new();
            if let Some(f) = index.get(name.as_str()).map(|i| &self.functions[*i]) {
                match &f.body {
                    Some(body) => references(&body.body, &mut found),
                    None => externals.push(f.name.clone())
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

        let durations = self
            .functions
            .iter()
            .filter(|f| used.contains(&*f.name))
            .filter_map(|f| f.ty.attributes.nops.map(|n| (f.name.clone(), n)))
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

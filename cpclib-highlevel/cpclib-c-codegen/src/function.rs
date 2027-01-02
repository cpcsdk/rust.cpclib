use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use cpclib_c_front::build::{bin, constant, resize};
use cpclib_c_front::ir::ExprKind::*;
use cpclib_c_front::ir::{
    ArgLoc, BinOp, Call, Callee, CmpOp, Expr, Function, Interrupt, Label, Reg, RetLoc, Stmt, Sym,
    Width, slot_name
};
use cpclib_c_preproc::{Loc, Sources};

use crate::emit::address;
use crate::machine::{self, ALL, Arg, Insn, Item, Names, Regs};
use crate::optimise::{Optimiser, Variable};
use crate::runtime;
use crate::timing::{self, Durations, Problem};

struct Generator<'a> {
    function: &'a Function,
    /// The functions that are in the same bank
    neighbours: &'a HashSet<Sym>,
    items: Vec<Item>,
    runtime: &'a mut BTreeSet<&'static str>,
    /// What the other functions and the variables are
    known: Known<'a>,
    nb_labels: usize,
    calls_by_pointer: usize
}

pub(crate) const GATE_ARRAY: &str = "gate_array";

/// What is known of the program
#[derive(Clone, Copy)]
pub(crate) struct Known<'a> {
    /// The registers that the functions already written modify
    pub clobbers: &'a HashMap<Sym, Regs>,
    /// The variables whose address is a multiple of 256
    pub pages: &'a HashSet<Sym>,
    /// `gate_array` is the one of the header, done where it is called
    pub gate_array: bool
}

/// What a program that has exact durations needs
pub(crate) struct Clock<'a> {
    pub durations: &'a dyn Durations,
    /// Something that has an exact duration calls the function
    pub steady: bool
}

/// A function, once written
pub(crate) struct Written {
    pub text: String,
    /// The registers it modifies
    pub clobbers: Regs,
    /// Its variables that are not in memory
    pub gone: HashSet<Sym>,
    /// When it is known, and always the same
    pub nops: Option<u32>
}

struct FunctionNames<'a> {
    function: &'a str,
    variables: Vec<Variable>
}

impl Names for FunctionNames<'_> {
    /// With the name of the function: `basmopt` looks for a bare `.label` in the
    /// last function of the file
    fn label(&self, label: Label) -> String {
        format!("{}.__{label}", self.function)
    }

    fn variable(&self, variable: usize) -> &str {
        &self.variables[variable].name
    }
}

pub(crate) fn generate(
    function: &Function,
    neighbours: &HashSet<Sym>,
    sources: &Sources,
    runtime: &mut BTreeSet<&'static str>,
    known: Known,
    optimised: bool,
    clock: Option<Clock>
) -> Result<Written, Problem> {
    let mut generator = Generator {
        function,
        neighbours,
        items: Vec::new(),
        runtime,
        known,
        nb_labels: function.nb_labels,
        calls_by_pointer: 0
    };
    generator.function(sources);
    let mut nb_labels = generator.nb_labels;
    let mut items = generator.items;
    let mut names = FunctionNames {
        function: &function.name,
        variables: Vec::new()
    };
    let mut gone = HashSet::new();
    if optimised || clock.is_some() {
        names.variables = private_variables(function, &mut items);
    }
    if optimised {
        let all = names.variables.len();
        let mut optimiser = Optimiser {
            variables: names.variables,
            result: match (function.interrupt, function.ret) {
                (Some(_), _) => ALL,
                (None, None) => 0,
                (None, Some(Width::B)) => machine::A,
                (None, Some(Width::W)) => machine::H | machine::L,
                (None, Some(Width::L)) => registers(Reg::DEHL)
            },
            // an interrupt does not expect it, and elsewhere the time does not matter as much
            uses_index: function.interrupt.is_none()
                && items.iter().any(|i| matches!(i, Item::Timer(_))),
            items,
            pending: Vec::new()
        };
        optimiser.run();
        items = optimiser.items;
        names.variables = optimiser.variables;
        let in_memory: HashSet<&str> = items
            .iter()
            .filter_map(|item| {
                match item {
                    Item::Op(op) => op.variable().map(|(v, ..)| &*names.variables[v].name),
                    _ => None
                }
            })
            .collect();
        gone = names.variables[..all]
            .iter()
            .filter(|v| !v.name.ends_with(HIGH))
            .filter(|v| {
                !in_memory.contains(&*v.name) && !in_memory.contains(&*format!("{}{HIGH}", v.name))
            })
            .map(|v| Sym::from(&*v.name))
            .collect();
    }
    let mut exact = function.nops.is_some() || items.iter().any(|i| matches!(i, Item::Timer(_)));
    let mut nops = None;
    if let Some(Clock { durations, steady }) = clock {
        timing::adjust(&mut items, function.nops, &mut nb_labels, durations)?;
        // the others may be long to follow
        if steady || function.nops.is_some() {
            nops = timing::measure(&items, optimised, exact, durations);
        }
        if steady
            && nops.is_none()
            && let Some(same) = timing::steady(&items, &mut nb_labels, durations)
        {
            items = same;
            exact = true;
            nops = timing::measure(&items, optimised, exact, durations);
        }
    }
    let clobbers = timing::clobbers(&items);
    let name = if function.bank.is_some() {
        banked_name(&function.name)
    }
    else {
        function.name.to_string()
    };
    Ok(Written {
        text: format!(
            "\n{name}:\n{}",
            machine::write(&items, &names, optimised, exact)
        ),
        clobbers,
        gone,
        nops
    })
}

/// What is added to the name of a variable of 32 bits for its second word
const HIGH: &str = "+2";

/// The variables that only the instructions of the function use, one or two bytes at
/// a time. They are recognised in the instructions.
fn private_variables(function: &Function, items: &mut [Item]) -> Vec<Variable> {
    // those of a recursive function are also saved around its calls
    if is_recursive(function) {
        return Vec::new();
    }
    let from_callers: HashSet<&Sym> = function
        .params
        .iter()
        .filter(|p| matches!(p.arg, ArgLoc::Slot(_)))
        .map(|p| &p.var)
        .collect();
    let mut sizes: HashMap<&str, u16> = function
        .locals
        .iter()
        .filter(|l| matches!(l.size, 1 | 2 | 4))
        .filter(|l| !l.volatile && !from_callers.contains(&l.sym))
        .map(|l| (&*l.sym, l.size))
        .collect();
    fn split(text: &str) -> (&str, Option<u16>) {
        match text.split_once(['+', '-']) {
            None => (text, Some(0)),
            Some((name, offset)) => {
                (
                    name,
                    offset
                        .parse()
                        .ok()
                        .filter(|_| text.as_bytes()[name.len()] == b'+')
                )
            },
        }
    }
    for item in items.iter() {
        let Item::Op(op) = item
        else {
            continue;
        };
        let size = if op.args.iter().any(|a| matches!(a, Arg::P(_))) {
            2
        }
        else {
            1
        };
        for arg in &op.args {
            match arg {
                Arg::Imm(text) => {
                    sizes.remove(split(text).0);
                },
                Arg::Mem(text) => {
                    let (name, offset) = split(text);
                    if let Some(total) = sizes.get(name)
                        // the two words of 32 bits are two variables
                        && offset.is_none_or(|offset| {
                            offset + size > *total || (size == 2 && offset == 1)
                        })
                    {
                        sizes.remove(name);
                    }
                },
                _ => {}
            }
        }
    }
    let variables: Vec<Variable> = function
        .locals
        .iter()
        .filter(|l| sizes.contains_key(&*l.sym))
        .flat_map(|l| {
            let high = (l.size == 4).then(|| format!("{}{HIGH}", l.sym));
            std::iter::once(l.sym.to_string()).chain(high)
        })
        .enumerate()
        .map(|(home, name)| Variable { name, home })
        .collect();
    let index: HashMap<&str, usize> = variables
        .iter()
        .enumerate()
        .map(|(i, v)| (v.name.as_str(), i))
        .collect();
    for item in items {
        if let Item::Op(op) = item {
            for arg in &mut op.args {
                if let Arg::Mem(text) = arg
                    && let (name, Some(offset)) = split(text)
                    && let Some(i) = index.get(name)
                {
                    *arg = Arg::Var(i + offset as usize / 2, offset as u8 % 2);
                }
            }
        }
    }
    variables
}

fn frame_size(function: &Function) -> u32 {
    function.locals.iter().map(|l| l.size as u32).sum()
}

/// Where the code of a function that is in a bank begins: its own name is the one
/// of a routine that connects the bank
pub(crate) fn banked_name(name: &str) -> String {
    format!("__banked_{name}")
}

fn is_recursive(function: &Function) -> bool {
    !function.reenters.is_empty() || function.reenters_by_pointer
}

/// The variables of a function
pub(crate) fn variables(function: &Function, gone: &HashSet<Sym>) -> String {
    let mut out = String::new();
    if is_recursive(function) {
        let _ = writeln!(out, "{}.__frame:", function.name);
    }
    for local in function.locals.iter().filter(|l| !gone.contains(&l.sym)) {
        let _ = writeln!(out, "{}: defs {}", local.sym, local.size);
    }
    // it is saved by words
    if is_recursive(function) && frame_size(function) % 2 == 1 {
        let _ = writeln!(out, "    defs 1");
    }
    out
}

/// The operand of `ld r,(...)` or `ld r,...` when the address is known
fn fixed(e: &Expr) -> Option<String> {
    match &e.kind {
        Const(v) => Some(v.to_string()),
        Addr(sym, offset) => Some(address(sym, *offset)),
        _ => None
    }
}

/// The address of the pointer `p` in `p++`, for a pointer to bytes. The front end writes
/// `p = (old = p) + 1, old`, and nothing else uses `old`.
fn post_increment(e: &Expr) -> Option<String> {
    let Comma(next, result) = &e.kind
    else {
        return None;
    };
    let Assign(to, value) = &next.kind
    else {
        return None;
    };
    let Bin(BinOp::Add, keep, step) = &value.kind
    else {
        return None;
    };
    let Assign(old, now) = &keep.kind
    else {
        return None;
    };
    let is_load = |e: &Expr, of: &Expr| matches!(&e.kind, Load(at) if **at == *of);
    (is_load(now, to) && is_load(result, old) && is_const(step, 1))
        .then(|| fixed(to))
        .flatten()
}

/// The address of the pointer `p` in `++p` or `--p`, for a pointer to bytes, and how it moves
fn pre_step(e: &Expr) -> Option<(String, &'static str)> {
    let Assign(to, value) = &e.kind
    else {
        return None;
    };
    let Bin(op @ (BinOp::Add | BinOp::Sub), old, by) = &value.kind
    else {
        return None;
    };
    let step = match (op, by.as_const()?) {
        (BinOp::Add, 1) | (BinOp::Sub, 0xFFFF) => "inc",
        (BinOp::Sub, 1) | (BinOp::Add, 0xFFFF) => "dec",
        _ => return None
    };
    matches!(&old.kind, Load(at) if at == to).then_some(())?;
    Some((fixed(to)?, step))
}

/// Evaluating it again gives the same thing, and does nothing
fn is_pure(e: &Expr) -> bool {
    let mut pure = true;
    e.visit(&mut |e| {
        pure &= !matches!(e.kind, Assign(..) | Call(_) | Copy { .. } | Volatile(_));
    });
    pure
}

/// A word that any pair can receive at once
fn direct_word(e: &Expr) -> Option<String> {
    debug_assert_eq!(e.width, Width::W);
    match &e.kind {
        Volatile(a) => direct_word(a),
        Load(a) => fixed(a).map(|a| format!("({a})")),
        _ => fixed(e)
    }
}

/// A byte that A can receive at once
fn direct_byte(e: &Expr) -> Option<String> {
    debug_assert_eq!(e.width, Width::B);
    match &e.kind {
        Const(v) => Some(v.to_string()),
        Volatile(a) => direct_byte(a),
        Load(a) => fixed(a).map(|a| format!("({a})")),
        _ => None
    }
}

/// The two words of 32 bits, the low one first, when any pair can receive them
fn direct_long(e: &Expr) -> Option<[String; 2]> {
    debug_assert_eq!(e.width, Width::L);
    match &e.kind {
        Const(v) => Some([(v & 0xFFFF).to_string(), (v >> 16).to_string()]),
        Load(a) => {
            let next = bin(BinOp::Add, (**a).clone(), constant(Width::W, 2));
            Some([format!("({})", fixed(a)?), format!("({})", fixed(&next)?)])
        },
        ZExt(a) if a.width == Width::W && !matches!(a.kind, Volatile(_)) => {
            Some([direct_word(a)?, "0".into()])
        },
        _ => None
    }
}

fn is_const(e: &Expr, value: u32) -> bool {
    e.as_const() == Some(value)
}

/// The word is between 0 and this, and no computation goes over it
fn upper_bound(e: &Expr) -> Option<u16> {
    if e.width != Width::W {
        return None;
    }
    match &e.kind {
        Const(v) => Some(*v as u16),
        ZExt(_) => Some(0xFF),
        Bin(op, a, b) => {
            let (x, y) = (upper_bound(a), upper_bound(b));
            match op {
                BinOp::Add => x?.checked_add(y?),
                BinOp::Mul => x?.checked_mul(y?),
                BinOp::Shl => x?.checked_mul(1u16.checked_shl(b.as_const()?)?),
                // one of the two is enough
                BinOp::And => Some(x.unwrap_or(0xFFFF).min(y.unwrap_or(0xFFFF))),
                BinOp::Shr { signed: false } => x.unwrap_or(0xFFFF).checked_shr(b.as_const()?),
                _ => None
            }
        },
        Cond(_, a, b) => Some(upper_bound(a)?.max(upper_bound(b)?)),
        _ => None
    }
}

/// Both bytes of a pair
fn halves(reg: Reg) -> (&'static str, &'static str) {
    match reg {
        Reg::BC => ("b", "c"),
        Reg::DE => ("d", "e"),
        Reg::IX => ("ixh", "ixl"),
        Reg::IY => ("iyh", "iyl"),
        _ => ("h", "l")
    }
}

impl Generator<'_> {
    fn op(&mut self, op: impl AsRef<str>) {
        self.items.push(Item::Op(Insn::parse(op.as_ref())));
    }

    fn label(&mut self) -> Label {
        self.nb_labels += 1;
        self.nb_labels - 1
    }

    fn place(&mut self, label: Label) {
        self.items.push(Item::Label(label));
    }

    fn jump(&mut self, label: Label) {
        self.items
            .push(Item::Op(Insn::new("jp", vec![Arg::To(label)])));
    }

    fn jump_if(&mut self, condition: &'static str, label: Label) {
        let args = vec![Arg::If(condition), Arg::To(label)];
        self.items.push(Item::Op(Insn::new("jp", args)));
    }

    fn call_to(&mut self, target: impl Into<String>, reads: Regs, writes: Regs) -> &mut Insn {
        let mut call = Insn::new("call", vec![Arg::Imm(target.into())]);
        call.reads = reads;
        call.writes = writes;
        self.items.push(Item::Op(call));
        match self.items.last_mut() {
            Some(Item::Op(call)) => call,
            _ => unreachable!("it has just been added")
        }
    }

    fn call_runtime(&mut self, name: &'static str) {
        self.runtime.insert(name);
        let (reads, writes) = runtime::registers(name);
        self.call_to(name, reads, writes);
    }

    /// What has just been written, from the item `start`, reads something volatile
    fn keep_from(&mut self, start: usize) {
        for item in &mut self.items[start..] {
            if let Item::Op(op) = item {
                op.keep |= op
                    .args
                    .iter()
                    .any(|a| matches!(a, Arg::Mem(_) | Arg::Ind(_)));
            }
        }
    }

    /// The same when it is the operand `e` that is volatile, read by an instruction
    /// that also does something else
    fn keep_operand(&mut self, e: &Expr, start: usize) {
        if matches!(e.kind, Volatile(_)) {
            self.keep_from(start);
        }
    }

    // -------------------------------------------------------- statements

    fn function(&mut self, sources: &Sources) {
        let function = self.function;
        let end = self.label();
        if let Some(interrupt) = function.interrupt {
            self.interrupt_registers(interrupt, "push");
        }
        self.prologue();
        let used = self.used_labels();
        let mut line = None;
        // the front end leaves nothing that cannot be executed
        let mut ended = false;
        for (i, stmt) in function.body.iter().enumerate() {
            if let Stmt::Label(l) = stmt {
                if used.contains(l) {
                    self.place(*l);
                    ended = false;
                }
                continue;
            }
            if let Stmt::Line(loc) = stmt {
                line = Some(*loc);
                continue;
            }
            // a jump to what follows
            if let Stmt::Jump(target) = stmt
                && function.body[i + 1..]
                    .iter()
                    .take_while(|s| matches!(s, Stmt::Label(_) | Stmt::Line(_)))
                    .any(|s| matches!(s, Stmt::Label(l) if l == target))
            {
                continue;
            }
            if let Some(loc) = line.take() {
                self.comment(loc, sources);
            }
            if function.interrupt.is_some() && matches!(stmt, Stmt::Return(_)) {
                self.jump(end);
            }
            else {
                self.statement(stmt);
            }
            ended = matches!(stmt, Stmt::Jump(_) | Stmt::Return(_) | Stmt::Switch { .. });
        }
        if let Some(interrupt) = function.interrupt {
            self.place(end);
            self.interrupt_registers(interrupt, "pop");
            self.op("ei");
            self.op("ret");
        }
        else if !ended {
            self.op("ret");
        }
    }

    /// C does not use the other ones
    fn interrupt_registers(&mut self, interrupt: Interrupt, op: &str) {
        let mut registers = vec!["af", "bc", "de", "hl"];
        if interrupt.saves_index {
            registers.extend(["ix", "iy"]);
        }
        if op == "pop" {
            registers.reverse();
        }
        for reg in registers {
            self.op(format!("{op} {reg}"));
        }
    }

    fn comment(&mut self, loc: Loc, sources: &Sources) {
        let text = sources.line_text(loc);
        let name = &sources.get(loc.file).name;
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        // `<cpc/hardware.h>` is the name of a header of the compiler
        let name = name.trim_end_matches('>');
        self.items
            .push(Item::Note(format!("{name}:{}: {text}", sources.line(loc))));
    }

    fn used_labels(&self) -> BTreeSet<Label> {
        let mut used = BTreeSet::new();
        for stmt in &self.function.body {
            match stmt {
                Stmt::Jump(l) | Stmt::Branch { target: l, .. } => {
                    used.insert(*l);
                },
                Stmt::Switch { cases, default, .. } => {
                    used.extend(cases.iter().map(|(_, l)| *l));
                    used.insert(*default);
                },
                _ => {}
            }
        }
        used
    }

    /// The registers go to the variables: the pairs, which may then receive something
    /// else, and A before the other bytes, as they need it.
    fn prologue(&mut self) {
        let mut params: Vec<_> = self
            .function
            .params
            .iter()
            .filter_map(|p| {
                match p.arg {
                    ArgLoc::Reg(reg) => Some((reg, p.var.clone())),
                    ArgLoc::Slot(_) => None
                }
            })
            .collect();
        params.sort_by_key(|(reg, _)| (reg.width() == Width::B, *reg != Reg::A));
        for (reg, var) in params {
            if reg == Reg::DEHL {
                self.op(format!("ld ({var}),hl"));
                self.op(format!("ld ({var}+2),de"));
                continue;
            }
            if reg.width() == Width::W {
                self.op(format!("ld ({var}),{}", reg.name()));
                continue;
            }
            if reg != Reg::A {
                self.op(format!("ld a,{}", reg.name()));
            }
            self.op(format!("ld ({var}),a"));
        }
    }

    fn statement(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Expr(e) => self.effects(e),
            Stmt::Jump(l) => self.jump(*l),
            Stmt::Branch { cond, when, target } => self.branch(cond, *when, *target),
            Stmt::Switch {
                value,
                cases,
                default
            } => self.switch(value, cases, *default),
            Stmt::Return(value) => {
                if let Some(value) = value {
                    self.value(value);
                }
                self.op("ret");
            },
            Stmt::Copy { to, from, len } => {
                self.op(format!("ld hl,{from}"));
                self.op(format!("ld de,{to}"));
                self.op(format!("ld bc,{len}"));
                self.op("ldir");
            },
            Stmt::Asm(text) => {
                let mut out = String::from("    ; noopt:begin\n");
                for line in text.trim_matches(['\r', '\n']).lines() {
                    out.push_str(line.trim_end());
                    out.push('\n');
                }
                out.push_str("    ; noopt:end\n");
                self.items.push(Item::Opaque(out));
            },
            Stmt::Takeover => self.call_runtime("__rt_takeover"),
            Stmt::Release => self.call_runtime("__rt_release"),
            Stmt::Wait(nops) => self.items.push(Item::Wait(*nops)),
            Stmt::Timer(timer) => self.items.push(Item::Timer(*timer)),
            Stmt::TimerEnd(id) => self.items.push(Item::TimerEnd(*id)),
            Stmt::Line(_) | Stmt::Label(_) => {}
        }
    }

    fn switch(&mut self, value: &Expr, cases: &[(u32, Label)], default: Label) {
        // what it comes from is enough
        let whole = value.width;
        let (value, signed) = match &value.kind {
            ZExt(a) => (&**a, false),
            SExt(a) => (&**a, true),
            _ => (value, false)
        };
        let width = value.width;
        let keep = |v: u32| {
            if signed {
                width.signed(v) == whole.signed(v)
            }
            else {
                v <= width.biggest()
            }
        };
        self.value(value);
        for (case, label) in cases.iter().filter(|(v, _)| keep(*v)) {
            match value.width {
                Width::B => {
                    self.op(format!("cp {}", case & 0xFF));
                    self.jump_if("z", *label);
                },
                Width::W => {
                    self.op(format!("ld de,{}", case & 0xFFFF));
                    self.op("or a");
                    self.op("sbc hl,de");
                    self.jump_if("z", *label);
                    self.op("add hl,de");
                },
                Width::L => {
                    let next = self.label();
                    for (i, (reg, byte)) in ["l", "h", "e", "d"]
                        .iter()
                        .zip(case.to_le_bytes())
                        .enumerate()
                    {
                        self.op(format!("ld a,{reg}"));
                        self.op(format!("cp {byte}"));
                        if i < 3 {
                            self.jump_if("nz", next);
                        }
                    }
                    self.jump_if("z", *label);
                    self.place(next);
                }
            }
        }
        self.jump(default);
    }

    /// Only the effects are wanted
    fn effects(&mut self, e: &Expr) {
        match &e.kind {
            _ if e.is_pure() => {},
            Volatile(_) => self.value(e),
            Assign(to, value) => self.assign(to, value, false),
            Copy {
                to,
                from,
                len,
                fast
            } => self.copy(to, from, (*len, *fast), false),
            Comma(a, b) => {
                self.effects(a);
                self.effects(b);
            },
            Neg(a) | Not(a) | SExt(a) | ZExt(a) | Trunc(a) | LNot(a) | Load(a) => self.effects(a),
            Bin(_, a, b) | Cmp { a, b, .. } => {
                self.effects(a);
                self.effects(b);
            },
            Call(call) => self.call(call, false),
            And(..) | Or(..) => {
                let end = self.label();
                self.branch(e, true, end);
                self.place(end);
            },
            Cond(c, a, b) => {
                let (no, end) = (self.label(), self.label());
                self.branch(c, false, no);
                self.effects(a);
                self.jump(end);
                self.place(no);
                self.effects(b);
                self.place(end);
            },
            Const(_) | Addr(..) => {}
        }
    }

    // ------------------------------------------------------------ values

    /// A byte in A, a word in HL, or 32 bits in DE and HL
    fn value(&mut self, e: &Expr) {
        match e.width {
            Width::B => self.byte(e),
            Width::W => self.word(e),
            Width::L => self.long(e)
        }
    }

    /// The byte `e` of a page: its high byte, and the one that is added. It cannot go to the
    /// next page.
    fn in_page<'e>(&self, e: &'e Expr) -> Option<(String, &'e Expr)> {
        let Bin(op @ (BinOp::Add | BinOp::Or), a, b) = &e.kind
        else {
            return None;
        };
        let page = |base: &Expr| {
            match &base.kind {
                Const(v) if v & 0xFF == 0 => Some((v >> 8).to_string()),
                Addr(sym, offset)
                    if *op == BinOp::Add && offset % 256 == 0 && self.known.pages.contains(sym) =>
                {
                    Some(format!("high({})", address(sym, *offset)))
                },
                _ => None
            }
        };
        match (&a.kind, &b.kind) {
            (_, ZExt(byte)) if byte.width == Width::B => Some((page(a)?, byte)),
            (ZExt(byte), _) if byte.width == Width::B => Some((page(b)?, byte)),
            _ => None
        }
    }

    /// Needs nothing but the destination
    fn byte(&mut self, e: &Expr) {
        if let Volatile(a) = &e.kind {
            let start = self.items.len();
            self.byte(a);
            self.keep_from(start);
            return;
        }
        if is_const(e, 0) {
            self.op("xor a");
            return;
        }
        if let Some(direct) = direct_byte(e) {
            self.op(format!("ld a,{direct}"));
            return;
        }
        match &e.kind {
            Load(a) => {
                // `*--p` and `*++p`, without HL that may be the address of something else
                if let Some((at, step)) = pre_step(a) {
                    self.op(format!("ld de,({at})"));
                    self.op(format!("{step} de"));
                    self.op(format!("ld ({at}),de"));
                    self.op("ld a,(de)");
                    return;
                }
                self.word(a);
                self.op("ld a,(hl)");
            },
            Bin(op, a, b) => {
                let start = self.items.len();
                self.byte_operation(*op, a, b);
                self.keep_operand(b, start);
            },
            Neg(a) => {
                self.byte(a);
                self.op("neg");
            },
            Not(a) => {
                self.byte(a);
                self.op("cpl");
            },
            Trunc(a) => {
                self.value(a);
                self.op("ld a,l");
            },
            Cmp { .. } | And(..) | Or(..) | LNot(_) => {
                let (no, end) = (self.label(), self.label());
                self.branch(e, false, no);
                self.op("ld a,1");
                self.jump(end);
                self.place(no);
                self.op("xor a");
                self.place(end);
            },
            Cond(c, a, b) => self.conditional(c, a, b),
            Assign(to, value) => self.assign(to, value, true),
            Call(call) => self.call(call, true),
            Comma(a, b) => {
                self.effects(a);
                self.byte(b);
            },
            Const(_) | Addr(..) | SExt(_) | ZExt(_) | Copy { .. } | Volatile(_) => {
                unreachable!("not a byte: {e:?}")
            }
        }
    }

    fn word(&mut self, e: &Expr) {
        if let Volatile(a) = &e.kind {
            let start = self.items.len();
            self.word(a);
            self.keep_from(start);
            return;
        }
        if let Some(direct) = direct_word(e) {
            self.op(format!("ld hl,{direct}"));
            return;
        }
        if let Some((page, byte)) = self.in_page(e) {
            match (&byte.kind, direct_byte(byte)) {
                // without A
                (Load(_), Some(at)) => self.op(format!("ld l,{at}")),
                _ => {
                    self.byte(byte);
                    self.op("ld l,a");
                }
            }
            self.op(format!("ld h,{page}"));
            return;
        }
        match &e.kind {
            Load(a) => {
                self.word(a);
                self.op("ld a,(hl)");
                self.op("inc hl");
                self.op("ld h,(hl)");
                self.op("ld l,a");
            },
            Bin(op, a, b) => self.word_operation(*op, a, b),
            Neg(a) => {
                self.word(a);
                self.negate();
            },
            Not(a) => {
                self.word(a);
                for r in ["l", "h"] {
                    self.op(format!("ld a,{r}"));
                    self.op("cpl");
                    self.op(format!("ld {r},a"));
                }
            },
            ZExt(a) => {
                self.byte(a);
                self.op("ld l,a");
                self.op("ld h,0");
            },
            SExt(a) => {
                self.byte(a);
                self.op("ld l,a");
                self.op("add a,a");
                self.op("sbc a,a");
                self.op("ld h,a");
            },
            Cond(c, a, b) => self.conditional(c, a, b),
            Assign(to, value) => self.assign(to, value, true),
            Copy {
                to,
                from,
                len,
                fast
            } => self.copy(to, from, (*len, *fast), true),
            Call(call) => self.call(call, true),
            Comma(a, b) => {
                self.effects(a);
                self.word(b);
            },
            Trunc(a) => self.value(a),
            Const(_) | Addr(..) | Cmp { .. } | And(..) | Or(..) | LNot(_) | Volatile(_) => {
                unreachable!("not a word: {e:?}")
            }
        }
    }

    /// 32 bits, the most significant ones in DE
    fn long(&mut self, e: &Expr) {
        if let Some([low, high]) = direct_long(e) {
            self.op(format!("ld hl,{low}"));
            self.op(format!("ld de,{high}"));
            return;
        }
        match &e.kind {
            Volatile(a) => {
                let start = self.items.len();
                self.long(a);
                self.keep_from(start);
            },
            Load(a) => {
                self.word(a);
                self.ops("ld e,(hl)|inc hl|ld d,(hl)|inc hl|ld a,(hl)|inc hl|ld h,(hl)|ld l,a");
                self.op("ex de,hl");
            },
            Bin(op, a, b) => self.long_operation(*op, a, b),
            Neg(a) => {
                self.long(a);
                self.call_runtime("__rt_neg32");
            },
            Not(a) => {
                self.long(a);
                for r in ["l", "h", "e", "d"] {
                    self.op(format!("ld a,{r}"));
                    self.op("cpl");
                    self.op(format!("ld {r},a"));
                }
            },
            ZExt(a) => {
                self.value(a);
                if a.width == Width::B {
                    self.ops("ld l,a|ld h,0");
                }
                self.op("ld de,0");
            },
            SExt(a) => {
                self.value(a);
                if a.width == Width::B {
                    self.ops("ld l,a|add a,a|sbc a,a|ld h,a");
                }
                else {
                    self.ops("ld a,h|add a,a|sbc a,a");
                }
                self.ops("ld e,a|ld d,a");
            },
            Cond(c, a, b) => self.conditional(c, a, b),
            Assign(to, value) => self.assign(to, value, true),
            Call(call) => self.call(call, true),
            Comma(a, b) => {
                self.effects(a);
                self.long(b);
            },
            Const(_)
            | Addr(..)
            | Trunc(_)
            | Copy { .. }
            | Cmp { .. }
            | And(..)
            | Or(..)
            | LNot(_) => {
                unreachable!("not 32 bits: {e:?}")
            }
        }
    }

    /// Several instructions
    fn ops(&mut self, ops: &str) {
        for op in ops.split('|').filter(|op| !op.is_empty()) {
            self.op(op);
        }
    }

    fn push_long(&mut self) {
        self.ops("push de|push hl");
    }

    /// The first number in DE and HL. What puts each word of the second one in BC is
    /// given: it has to be executed once, the low word first, and keeps the flags.
    fn two_longs(&mut self, a: &Expr, b: &Expr) -> [String; 2] {
        if let Some(words) = direct_long(b) {
            self.long(a);
            return words.map(|word| format!("ld bc,{word}"));
        }
        self.long(b);
        self.push_long();
        self.long(a);
        ["pop bc".into(), "pop bc".into()]
    }

    fn long_operation(&mut self, op: BinOp, a: &Expr, b: &Expr) {
        match (op, b.as_const()) {
            (BinOp::Add, Some(1)) => {
                let end = self.label();
                self.long(a);
                self.ops("inc hl|ld a,h|or l");
                self.jump_if("nz", end);
                self.op("inc de");
                self.place(end);
            },
            (BinOp::Add, Some(v)) if v < 0x10000 => {
                let end = self.label();
                self.long(a);
                self.op(format!("ld bc,{v}"));
                self.op("add hl,bc");
                self.jump_if("nc", end);
                self.op("inc de");
                self.place(end);
            },
            (BinOp::Add, _) => {
                // the order does not matter
                let (a, b) = if direct_long(a).is_some() {
                    (b, a)
                }
                else {
                    (a, b)
                };
                let [low, high] = self.two_longs(a, b);
                self.op(low);
                self.ops("add hl,bc|ex de,hl");
                self.op(high);
                self.ops("adc hl,bc|ex de,hl");
            },
            (BinOp::Sub, _) => {
                let [low, high] = self.two_longs(a, b);
                self.op(low);
                self.ops("or a|sbc hl,bc|ex de,hl");
                self.op(high);
                self.ops("sbc hl,bc|ex de,hl");
            },
            (BinOp::And | BinOp::Or | BinOp::Xor, Some(v)) => {
                self.long(a);
                for (reg, byte) in ["l", "h", "e", "d"].iter().zip(v.to_le_bytes()) {
                    self.logic_constant(op, reg, byte);
                }
            },
            (BinOp::And | BinOp::Or | BinOp::Xor, None) => {
                let words = self.two_longs(a, b);
                let name = logic_name(op);
                for (word, [high, low]) in words.iter().zip([["h", "l"], ["d", "e"]]) {
                    self.op(word);
                    for (r, s) in [(low, "c"), (high, "b")] {
                        self.op(format!("ld a,{r}"));
                        self.op(format!("{name} {s}"));
                        self.op(format!("ld {r},a"));
                    }
                }
            },
            (BinOp::Mul, _) => {
                for (signed, routine) in [(false, "__rt_mulu32"), (true, "__rt_muls32")] {
                    if let (Some(a), Some(b)) = (as_word(a, signed), as_word(b, signed)) {
                        self.two_words(&a, &b);
                        self.call_runtime(routine);
                        return;
                    }
                }
                self.long_call(a, b, "__rt_mul32");
            },
            (BinOp::Div { signed }, _) => {
                self.long_call(a, b, if signed { "__rt_divs32" } else { "__rt_divu32" });
            },
            (BinOp::Mod { signed }, _) => {
                self.long_call(a, b, if signed { "__rt_divs32" } else { "__rt_divu32" });
                self.ops("ld d,b|ld e,c|push ix|pop hl");
            },
            (BinOp::Shl | BinOp::Shr { .. }, Some(count)) => {
                self.long(a);
                self.shift_long(op, count);
            },
            (BinOp::Shl | BinOp::Shr { .. }, None) => {
                self.long(a);
                if direct_byte(b).is_some() {
                    self.byte(b);
                }
                else {
                    self.push_long();
                    self.byte(b);
                    self.ops("pop hl|pop de");
                }
                self.call_runtime(shift_routine(op));
            }
        }
    }

    /// The second number goes to BC and IX
    fn long_call(&mut self, a: &Expr, b: &Expr, routine: &'static str) {
        self.long(b);
        self.push_long();
        self.long(a);
        self.ops("pop ix|pop bc");
        self.call_runtime(routine);
    }

    fn shift_long(&mut self, op: BinOp, count: u32) {
        let signed = op == BinOp::Shr { signed: true };
        if count >= 32 && !signed {
            self.ops("ld hl,0|ld de,0");
            return;
        }
        let count = count.min(31);
        // whole bytes first: what remains has less registers to shift
        let (bytes, bits) = (count / 8, count % 8);
        let steps: &[&str] = if op == BinOp::Shl {
            self.ops(match bytes {
                0 => "",
                1 => "ld d,e|ld e,h|ld h,l|ld l,0",
                2 => "ex de,hl|ld hl,0",
                _ => "ld d,l|ld e,0|ld hl,0"
            });
            match bytes {
                0 | 1 => &["add hl,hl", "rl e", "rl d"],
                2 => &["sla e", "rl d"],
                _ => &["sla d"]
            }
        }
        else {
            if signed {
                // the sign in A
                self.ops(match bytes {
                    0 => "",
                    1 => "ld l,h|ld h,e|ld e,d|ld a,d|add a,a|sbc a,a|ld d,a",
                    2 => "ex de,hl|ld a,h|add a,a|sbc a,a|ld e,a|ld d,a",
                    _ => "ld l,d|ld a,d|add a,a|sbc a,a|ld h,a|ld e,a|ld d,a"
                });
            }
            else {
                self.ops(match bytes {
                    0 => "",
                    1 => "ld l,h|ld h,e|ld e,d|ld d,0",
                    2 => "ex de,hl|ld de,0",
                    _ => "ld l,d|ld h,0|ld de,0"
                });
            }
            match (bytes, signed) {
                (0, true) => &["sra d", "rr e", "rr h", "rr l"],
                (0, false) => &["srl d", "rr e", "rr h", "rr l"],
                (1, true) => &["sra e", "rr h", "rr l"],
                (1, false) => &["srl e", "rr h", "rr l"],
                (2, true) => &["sra h", "rr l"],
                (2, false) => &["srl h", "rr l"],
                (_, true) => &["sra l"],
                (_, false) => &["srl l"]
            }
        };
        if bits as usize * steps.len() > 9 {
            self.op(format!("ld a,{bits}"));
            self.call_runtime(shift_routine(op));
            return;
        }
        for _ in 0..bits {
            for step in steps {
                self.op(step);
            }
        }
    }

    fn conditional(&mut self, c: &Expr, a: &Expr, b: &Expr) {
        let (no, end) = (self.label(), self.label());
        self.branch(c, false, no);
        self.value(a);
        self.jump(end);
        self.place(no);
        self.value(b);
        self.place(end);
    }

    fn negate(&mut self) {
        for line in ["xor a", "sub l", "ld l,a", "sbc a,a", "sub h", "ld h,a"] {
            self.op(line);
        }
    }

    /// A word in DE, HL being kept. Says no when it is not possible.
    fn word_in_de(&mut self, e: &Expr) -> bool {
        if let Some(direct) = direct_word(e) {
            self.op(format!("ld de,{direct}"));
            self.keep_operand(e, self.items.len() - 1);
            return true;
        }
        match &e.kind {
            ZExt(byte) if direct_byte(byte).is_some() => {
                self.byte(byte);
                self.op("ld e,a");
                self.op("ld d,0");
                true
            },
            _ => false
        }
    }

    fn is_simple_word(e: &Expr) -> bool {
        direct_word(e).is_some() || matches!(&e.kind, ZExt(b) if direct_byte(b).is_some())
    }

    /// The first word in HL, and the second in DE
    fn two_words(&mut self, a: &Expr, b: &Expr) {
        if Self::is_simple_word(b) {
            self.word(a);
            self.word_in_de(b);
        }
        else if Self::is_simple_word(a) {
            self.word(b);
            self.op("ex de,hl");
            // what is simple may only need A besides HL
            self.word(a);
        }
        else {
            self.word(b);
            self.op("push hl");
            self.word(a);
            self.op("pop de");
        }
    }

    fn word_operation(&mut self, op: BinOp, a: &Expr, b: &Expr) {
        let value = b.as_const();
        match (op, value) {
            (BinOp::Add, Some(v)) if (v as i16).unsigned_abs() <= 3 => {
                self.word(a);
                let op = if (v as i16) > 0 { "inc hl" } else { "dec hl" };
                for _ in 0..(v as i16).unsigned_abs() {
                    self.op(op);
                }
            },
            // the next line of the screen: only the high byte changes
            (BinOp::Add, Some(v)) if v & 0xFF == 0 => {
                self.word(a);
                let high = (v >> 8) as i8;
                if high.unsigned_abs() <= 3 {
                    for _ in 0..high.unsigned_abs() {
                        self.op(if high > 0 { "inc h" } else { "dec h" });
                    }
                }
                else {
                    self.op("ld a,h");
                    self.op(format!("add a,{}", v >> 8));
                    self.op("ld h,a");
                }
            },
            (BinOp::Add, _) => {
                // the order does not matter
                if Self::is_simple_word(a) && !Self::is_simple_word(b) {
                    self.two_words(b, a);
                }
                else {
                    self.two_words(a, b);
                }
                self.op("add hl,de");
            },
            (BinOp::Sub, _) => {
                self.two_words(a, b);
                self.op("or a");
                self.op("sbc hl,de");
            },
            (BinOp::And | BinOp::Or | BinOp::Xor, Some(v)) => {
                self.word(a);
                self.logic_constant(op, "l", v as u8);
                self.logic_constant(op, "h", (v >> 8) as u8);
            },
            (BinOp::And | BinOp::Or | BinOp::Xor, None) => {
                self.two_words(a, b);
                let name = logic_name(op);
                for (r, s) in [("l", "e"), ("h", "d")] {
                    self.op(format!("ld a,{r}"));
                    self.op(format!("{name} {s}"));
                    self.op(format!("ld {r},a"));
                }
            },
            (BinOp::Mul, Some(v)) => {
                self.word(a);
                self.multiply_word(v);
            },
            (BinOp::Mul, None) => {
                self.two_words(a, b);
                self.call_runtime("__rt_mul16");
            },
            (BinOp::Div { signed }, _) => {
                self.two_words(a, b);
                self.call_runtime(if signed { "__rt_divs16" } else { "__rt_divu16" });
            },
            (BinOp::Mod { signed }, _) => {
                self.two_words(a, b);
                self.call_runtime(if signed { "__rt_divs16" } else { "__rt_divu16" });
                self.op("ex de,hl");
            },
            (BinOp::Shl | BinOp::Shr { .. }, Some(count)) => {
                self.word(a);
                self.shift_word(op, count);
            },
            (BinOp::Shl | BinOp::Shr { .. }, None) => {
                if direct_byte(b).is_some() {
                    self.word(a);
                    self.byte(b);
                }
                else {
                    self.word(a);
                    self.op("push hl");
                    self.byte(b);
                    self.op("pop hl");
                }
                self.call_runtime(match op {
                    BinOp::Shl => "__rt_shl16",
                    BinOp::Shr { signed: true } => "__rt_shrs16",
                    _ => "__rt_shru16"
                });
            }
        }
    }

    fn logic_constant(&mut self, op: BinOp, reg: &str, value: u8) {
        match (op, value) {
            (BinOp::And, 0xFF) | (BinOp::Or | BinOp::Xor, 0) => {},
            (BinOp::And, 0) => self.op(format!("ld {reg},0")),
            (BinOp::Or, 0xFF) => self.op(format!("ld {reg},255")),
            _ => {
                self.op(format!("ld a,{reg}"));
                self.op(format!("{} {value}", logic_name(op)));
                self.op(format!("ld {reg},a"));
            }
        }
    }

    /// By additions, from the most significant bit
    fn multiply_word(&mut self, by: u32) {
        if by == 0 {
            self.op("ld hl,0");
            return;
        }
        let top = by.ilog2();
        let odd = by >> by.trailing_zeros();
        if odd.count_ones() > 4 {
            self.op(format!("ld de,{by}"));
            self.call_runtime("__rt_mul16");
            return;
        }
        if odd != 1 {
            self.op("ld d,h");
            self.op("ld e,l");
        }
        for bit in (0..top).rev() {
            self.op("add hl,hl");
            if by & (1 << bit) != 0 {
                self.op("add hl,de");
            }
        }
    }

    fn shift_word(&mut self, op: BinOp, count: u32) {
        let signed = op == BinOp::Shr { signed: true };
        let count = if count >= 16 {
            if !signed {
                self.op("ld hl,0");
                return;
            }
            15
        }
        else {
            count
        };
        match op {
            // by 8, and back by 1
            BinOp::Shl if count == 7 => {
                for line in ["srl h", "rr l", "ld h,l", "ld l,0", "rr l"] {
                    self.op(line);
                }
            },
            BinOp::Shr { .. } if count == 7 => {
                self.op("add hl,hl");
                self.op("ld l,h");
                self.op("sbc a,a");
                if !signed {
                    self.op("and 1");
                }
                self.op("ld h,a");
            },
            BinOp::Shl => {
                if count >= 8 {
                    self.op("ld h,l");
                    self.op("ld l,0");
                }
                for _ in 0..count % 8 {
                    self.op(if count >= 8 { "sla h" } else { "add hl,hl" });
                }
            },
            _ => {
                let shift = if signed { "sra" } else { "srl" };
                if count >= 8 {
                    self.op("ld l,h");
                    if signed {
                        self.op("ld a,h");
                        self.op("add a,a");
                        self.op("sbc a,a");
                        self.op("ld h,a");
                    }
                    else {
                        self.op("ld h,0");
                    }
                    for _ in 0..count % 8 {
                        self.op(format!("{shift} l"));
                    }
                }
                else {
                    for _ in 0..count {
                        self.op(format!("{shift} h"));
                        self.op("rr l");
                    }
                }
            }
        }
    }

    /// The first byte in A, and the text of the second as an operand
    fn two_bytes(&mut self, a: &Expr, b: &Expr) -> String {
        if let Some(value) = b.as_const() {
            self.byte(a);
            return value.to_string();
        }
        // HL is used if it stays in memory: see `Insn::through_hl`
        if let Some(from) = direct_byte(b) {
            self.byte(a);
            return from;
        }
        if let Load(from) = &b.kind
            && let Load(pointer) = &from.kind
            && let Some(pointer) = fixed(pointer)
        {
            self.byte(a);
            self.op(format!("ld hl,({pointer})"));
            return "(hl)".into();
        }
        if let Load(from) = &b.kind
            && let Some((_, byte)) = self.in_page(from)
            && matches!(byte.kind, Load(_))
            && direct_byte(byte).is_some()
        {
            self.byte(a);
            // A is not needed for it
            self.word(from);
            return "(hl)".into();
        }
        self.byte(b);
        if direct_byte(a).is_some() {
            self.op("ld c,a");
            self.byte(a);
            return "c".into();
        }
        self.op("push af");
        self.byte(a);
        self.op("pop bc");
        "b".into()
    }

    fn byte_operation(&mut self, op: BinOp, a: &Expr, b: &Expr) {
        let value = b.as_const();
        match (op, value) {
            (BinOp::Add, Some(1)) => {
                self.byte(a);
                self.op("inc a");
            },
            (BinOp::Add, Some(255)) => {
                self.byte(a);
                self.op("dec a");
            },
            (BinOp::Add, _) => {
                let second = self.two_bytes(a, b);
                self.op(format!("add a,{second}"));
            },
            (BinOp::Sub, _) => {
                let second = self.two_bytes(a, b);
                self.op(format!("sub {second}"));
            },
            (BinOp::And | BinOp::Or | BinOp::Xor, _) => {
                let second = self.two_bytes(a, b);
                self.op(format!("{} {second}", logic_name(op)));
            },
            (BinOp::Mul, Some(v)) if (v >> v.trailing_zeros().min(8)).count_ones() <= 4 => {
                self.byte(a);
                let v = v as u8;
                if v == 0 {
                    self.op("xor a");
                    return;
                }
                let top = 7 - v.leading_zeros();
                if !v.is_power_of_two() {
                    self.op("ld c,a");
                }
                for bit in (0..top).rev() {
                    self.op("add a,a");
                    if v & (1 << bit) != 0 {
                        self.op("add a,c");
                    }
                }
            },
            (BinOp::Mul | BinOp::Div { .. } | BinOp::Mod { .. }, _) => {
                let second = self.two_bytes(a, b);
                if second != "c" {
                    self.op(format!("ld c,{second}"));
                }
                if op == BinOp::Mul {
                    self.call_runtime("__rt_mul8");
                    return;
                }
                // the front end only asks for bytes without sign
                self.call_runtime("__rt_divu8");
                if matches!(op, BinOp::Mod { .. }) {
                    self.op("ld a,b");
                }
            },
            (BinOp::Shl | BinOp::Shr { .. }, Some(count)) => {
                self.byte(a);
                self.shift_byte(op, count);
            },
            (BinOp::Shl | BinOp::Shr { .. }, None) => {
                // B times; 0 is possible
                let second = self.two_bytes(a, b);
                if second != "b" {
                    self.op(format!("ld b,{second}"));
                }
                let (next, test) = (self.label(), self.label());
                self.op("inc b");
                self.jump(test);
                self.place(next);
                self.op(match op {
                    BinOp::Shl => "add a,a",
                    BinOp::Shr { signed: true } => "sra a",
                    _ => "srl a"
                });
                self.place(test);
                self.items
                    .push(Item::Op(Insn::new("djnz", vec![Arg::To(next)])));
            }
        }
    }

    fn shift_byte(&mut self, op: BinOp, count: u32) {
        match op {
            BinOp::Shr { signed: true } => {
                for _ in 0..count.min(7) {
                    self.op("sra a");
                }
            },
            _ if count >= 8 => self.op("xor a"),
            BinOp::Shl => {
                for _ in 0..count {
                    self.op("add a,a");
                }
            },
            _ if count <= 2 => {
                for _ in 0..count {
                    self.op("srl a");
                }
            },
            _ => {
                if count < 5 {
                    for _ in 0..count {
                        self.op("rrca");
                    }
                }
                else {
                    for _ in 0..8 - count {
                        self.op("rlca");
                    }
                }
                self.op(format!("and {}", 0xFF >> count));
            }
        }
    }

    // ------------------------------------------------------- assignments

    /// The result is the address of the copy
    fn copy(&mut self, to: &Expr, from: &Expr, (len, fast): (u16, bool), wanted: bool) {
        // up to 3, `ldi` is not longer than `ldir` and its counter
        let max_unrolled = if fast { 256 } else { 3 };
        self.two_words(from, to);
        let known = fixed(to);
        if wanted && known.is_none() {
            self.op("push de");
        }
        if len <= max_unrolled {
            for _ in 0..len {
                self.op("ldi");
            }
        }
        else {
            self.op(format!("ld bc,{len}"));
            self.op("ldir");
        }
        match known {
            Some(to) if wanted => self.op(format!("ld hl,{to}")),
            None if wanted => self.op("pop hl"),
            _ => {}
        }
    }

    fn assign(&mut self, to: &Expr, value: &Expr, wanted: bool) {
        if value.width == Width::L {
            self.assign_long(to, value, wanted);
            return;
        }
        if let Some(to) = fixed(to) {
            self.value(value);
            let reg = if value.width == Width::B { "a" } else { "hl" };
            self.op(format!("ld ({to}),{reg}"));
            return;
        }
        let pointer = direct_word(to);
        match value.width {
            Width::B => {
                if let Some(v) = value.as_const()
                    && !wanted
                {
                    self.word(to);
                    self.op(format!("ld (hl),{v}"));
                    return;
                }
                // `*p = table[*p]`, with a table that has its own page
                if let Load(from) = &value.kind
                    && let Some((page, byte)) = self.in_page(from)
                    && matches!(&byte.kind, Load(at) if **at == *to && is_pure(at))
                {
                    self.word(to);
                    self.op("ld e,(hl)");
                    self.op(format!("ld d,{page}"));
                    self.op("ld a,(de)");
                    self.op("ld (hl),a");
                    return;
                }
                // `*p++ = value`, without HL that may be the address of something else
                if let Some(at) = post_increment(to) {
                    self.byte(value);
                    self.op(format!("ld de,({at})"));
                    self.op("ld (de),a");
                    self.op("inc de");
                    self.op(format!("ld ({at}),de"));
                    return;
                }
                if let Some(pointer) = pointer {
                    self.byte(value);
                    self.op(format!("ld hl,{pointer}"));
                }
                else if direct_byte(value).is_some() {
                    self.word(to);
                    self.byte(value);
                }
                else {
                    self.byte(value);
                    self.op("push af");
                    self.word(to);
                    self.op("pop af");
                }
                self.op("ld (hl),a");
            },
            _ => {
                if direct_word(value).is_some() {
                    self.word(to);
                    self.word_in_de(value);
                }
                else if let Some(pointer) = pointer {
                    self.word(value);
                    self.op("ex de,hl");
                    self.op(format!("ld hl,{pointer}"));
                }
                else {
                    self.word(value);
                    self.op("push hl");
                    self.word(to);
                    self.op("pop de");
                }
                self.op("ld (hl),e");
                self.op("inc hl");
                self.op("ld (hl),d");
                if wanted {
                    self.op("ex de,hl");
                }
            }
        }
    }

    fn assign_long(&mut self, to: &Expr, value: &Expr, wanted: bool) {
        if let Some(low) = fixed(to) {
            let high = bin(BinOp::Add, to.clone(), constant(Width::W, 2));
            self.long(value);
            self.op(format!("ld ({low}),hl"));
            self.op(format!("ld ({}),de", fixed(&high).expect("it is near")));
            return;
        }
        // the low word goes to DE, and the other one to BC
        if let Some(words) = direct_long(value) {
            self.word(to);
            for (pair, word) in ["de", "bc"].iter().zip(words) {
                self.op(format!("ld {pair},{word}"));
            }
        }
        else if let Some(pointer) = direct_word(to) {
            self.long(value);
            self.ops("ld b,d|ld c,e|ex de,hl");
            self.op(format!("ld hl,{pointer}"));
        }
        else {
            self.long(value);
            self.push_long();
            self.word(to);
            self.ops("pop de|pop bc");
        }
        self.ops("ld (hl),e|inc hl|ld (hl),d|inc hl|ld (hl),c|inc hl|ld (hl),b");
        if wanted {
            self.ops("ex de,hl|ld d,b|ld e,c");
        }
    }

    // -------------------------------------------------------- conditions

    /// Jump to `target` when the condition is `when`
    fn branch(&mut self, e: &Expr, when: bool, target: Label) {
        match &e.kind {
            Const(v) => {
                if (*v != 0) == when {
                    self.jump(target);
                }
            },
            LNot(a) => self.branch(a, !when, target),
            And(a, b) | Or(a, b) => {
                // the value that decides alone
                let decisive = matches!(e.kind, Or(..));
                if when == decisive {
                    self.branch(a, when, target);
                    self.branch(b, when, target);
                }
                else {
                    let end = self.label();
                    self.branch(a, decisive, end);
                    self.branch(b, when, target);
                    self.place(end);
                }
            },
            Comma(a, b) => {
                self.effects(a);
                self.branch(b, when, target);
            },
            Cmp { op, signed, a, b } => {
                let op = if when { *op } else { op.inverse() };
                self.compare(op, *signed, a, b, target);
            },
            Call(call) if matches!(call.ret, Some(RetLoc::Carry | RetLoc::Zero)) => {
                let carry = call.ret == Some(RetLoc::Carry);
                self.call(call, false);
                self.jump_if(
                    match (carry, when) {
                        (true, true) => "c",
                        (true, false) => "nc",
                        (false, true) => "z",
                        (false, false) => "nz"
                    },
                    target
                );
            },
            _ => {
                self.value(e);
                self.test_zero(e.width);
                self.jump_if(if when { "nz" } else { "z" }, target);
            }
        }
    }

    fn test_zero(&mut self, width: Width) {
        match width {
            Width::B => self.op("or a"),
            Width::W => self.ops("ld a,h|or l"),
            Width::L => self.ops("ld a,h|or l|or e|or d")
        }
    }

    fn compare(&mut self, op: CmpOp, signed: bool, a: &Expr, b: &Expr, target: Label) {
        let width = a.width;
        // against 0, the sign and the zero flag are enough
        if is_const(b, 0) {
            match (op, signed) {
                (CmpOp::Eq | CmpOp::Ne, _) | (CmpOp::Le | CmpOp::Gt, false) => {
                    self.value(a);
                    self.test_zero(width);
                    let zero = matches!(op, CmpOp::Eq | CmpOp::Le);
                    self.jump_if(if zero { "z" } else { "nz" }, target);
                    return;
                },
                (CmpOp::Lt, false) => {
                    self.effects(a);
                    return;
                },
                (CmpOp::Ge, false) => {
                    self.effects(a);
                    self.jump(target);
                    return;
                },
                (CmpOp::Lt | CmpOp::Ge, true) => {
                    self.value(a);
                    self.op(match width {
                        Width::B => "bit 7,a",
                        Width::W => "bit 7,h",
                        Width::L => "bit 7,d"
                    });
                    self.jump_if(if op == CmpOp::Lt { "nz" } else { "z" }, target);
                    return;
                },
                _ => {}
            }
        }
        // neither can be negative
        let is_positive = |e: &Expr| upper_bound(e).is_some_and(|max| max < 0x8000);
        let signed = signed && !(is_positive(a) && is_positive(b));
        // without the sign, once the order of the two halves is exchanged
        if signed && !matches!(op, CmpOp::Eq | CmpOp::Ne) {
            let flip = |e: &Expr| {
                let sign = 1 << (width.bits() - 1);
                bin(BinOp::Xor, e.clone(), constant(width, sign))
            };
            self.compare(op, false, &flip(a), &flip(b), target);
            return;
        }
        // only < and >= are given by the carry
        match (op, b.as_const()) {
            (CmpOp::Le | CmpOp::Gt, Some(v)) => {
                if v == width.biggest() {
                    self.effects(a);
                    if op == CmpOp::Le {
                        self.jump(target);
                    }
                    return;
                }
                let op = if op == CmpOp::Le {
                    CmpOp::Lt
                }
                else {
                    CmpOp::Ge
                };
                self.compare(op, false, a, &constant(width, v as i64 + 1), target);
                return;
            },
            (CmpOp::Le | CmpOp::Gt, None) => {
                self.compare_registers(op.swapped(), b, a, target);
                return;
            },
            _ => {}
        }
        self.compare_registers(op, a, b, target);
    }

    fn compare_registers(&mut self, op: CmpOp, a: &Expr, b: &Expr, target: Label) {
        match a.width {
            Width::L => {
                if let (CmpOp::Lt | CmpOp::Ge, Some(v)) = (op, b.as_const()) {
                    self.long(a);
                    let mut name = "sub ";
                    for (reg, byte) in ["l", "h", "e", "d"].iter().zip(v.to_le_bytes()) {
                        self.op(format!("ld a,{reg}"));
                        self.op(format!("{name}{byte}"));
                        name = "sbc a,";
                    }
                }
                else {
                    let [low, high] = self.two_longs(a, b);
                    self.op(low);
                    self.ops("or a|sbc hl,bc");
                    self.op(high);
                    let end = self.label();
                    match op {
                        CmpOp::Eq => self.jump_if("nz", end),
                        CmpOp::Ne => self.jump_if("nz", target),
                        _ => {}
                    }
                    self.ops("ex de,hl|sbc hl,bc");
                    if op == CmpOp::Eq {
                        self.jump_if("z", target);
                        self.place(end);
                        return;
                    }
                }
            },
            Width::B => {
                let start = self.items.len();
                let second = self.two_bytes(a, b);
                self.op(format!("cp {second}"));
                self.keep_operand(b, start);
            },
            Width::W => {
                if let (CmpOp::Lt | CmpOp::Ge, Some(v)) = (op, b.as_const()) {
                    // only the carry is needed
                    self.word(a);
                    if v & 0xFF == 0 {
                        self.op("ld a,h");
                        self.op(format!("cp {}", v >> 8));
                    }
                    else {
                        self.op("ld a,l");
                        self.op(format!("sub {}", v & 0xFF));
                        self.op("ld a,h");
                        self.op(format!("sbc a,{}", v >> 8));
                    }
                }
                else {
                    self.two_words(a, b);
                    self.op("or a");
                    self.op("sbc hl,de");
                }
            }
        }
        self.jump_if(
            match op {
                CmpOp::Eq => "z",
                CmpOp::Ne => "nz",
                CmpOp::Lt => "c",
                CmpOp::Ge => "nc",
                _ => unreachable!("done by exchanging the operands")
            },
            target
        );
    }

    // ------------------------------------------------------------- calls

    fn call(&mut self, call: &Call, wanted: bool) {
        let reenters = match &call.callee {
            Callee::Sym(name) => self.function.reenters.contains(name),
            Callee::Ptr(_) => self.function.reenters_by_pointer,
            Callee::At(..) => false
        };
        let frame = frame_size(self.function).div_ceil(2);
        if reenters {
            // the front end has already computed the arguments with effects
            for i in 0..frame {
                self.op(format!("ld hl,({}.__frame+{})", self.function.name, i * 2));
                self.op("push hl");
            }
        }
        self.arguments(call);
        let reads = call
            .args
            .iter()
            .map(|(_, at)| {
                match at {
                    ArgLoc::Reg(reg) => registers(*reg),
                    ArgLoc::Slot(_) => 0
                }
            })
            .fold(0, |all, one| all | one);
        let writes = match &call.clobbers {
            None => ALL,
            Some(regs) => {
                let result = match call.ret {
                    Some(RetLoc::Reg(reg)) => registers(reg),
                    _ => 0
                };
                regs.iter()
                    .fold(reads | result | machine::FLAGS, |all, reg| {
                        all | registers(*reg)
                    })
            }
        };
        match &call.callee {
            Callee::Sym(name) if self.known.gate_array && &**name == GATE_ARRAY => {
                self.op("ld b,127");
                self.op("out (c),a");
            },
            Callee::Sym(name) if self.neighbours.contains(name) => {
                let writes = self.known.clobbers.get(name).copied().unwrap_or(ALL);
                self.call_to(banked_name(name), reads, writes);
            },
            Callee::Sym(name) => {
                // what is known is better than what is declared
                let writes = self.known.clobbers.get(name).copied().unwrap_or(writes);
                self.call_to(&**name, reads, writes);
            },
            Callee::At(at, name) => {
                let note = Some(name.to_string());
                self.call_to(format!("#{at:04x}"), reads, writes).note = note;
            },
            Callee::Ptr(_) if call.is_through_hl() => {
                self.runtime.insert("__rt_call_hl");
                self.call_to("__rt_call_hl", reads | machine::H | machine::L, ALL);
            },
            Callee::Ptr(_) => {
                // the address has been written in the instruction
                self.calls_by_pointer += 1;
                let n = self.calls_by_pointer;
                self.items.push(Item::Mark(format!(
                    "    ; noopt:begin\n{}.__call{n}:",
                    self.function.name
                )));
                self.call_to("0", reads, ALL);
                self.items.push(Item::Mark("    ; noopt:end".into()));
            }
        }
        if wanted {
            self.result(call);
        }
        if reenters {
            // neither the result nor the flags are modified
            for i in (0..frame).rev() {
                self.op("pop bc");
                self.op(format!("ld ({}.__frame+{}),bc", self.function.name, i * 2));
            }
        }
    }

    /// The result goes to A or HL
    fn result(&mut self, call: &Call) {
        match call.ret {
            None | Some(RetLoc::Reg(Reg::A | Reg::HL | Reg::DEHL)) => {},
            Some(RetLoc::Reg(Reg::DE)) => self.op("ex de,hl"),
            Some(RetLoc::Reg(reg)) if reg.width() == Width::W => {
                if matches!(reg, Reg::IX | Reg::IY) {
                    self.op(format!("push {}", reg.name()));
                    self.op("pop hl");
                }
                else {
                    self.op("ld h,b");
                    self.op("ld l,c");
                }
            },
            Some(RetLoc::Reg(reg)) => self.op(format!("ld a,{}", reg.name())),
            Some(RetLoc::Carry) => {
                self.op("sbc a,a");
                self.op("and 1");
            },
            Some(RetLoc::Zero) => {
                let end = self.label();
                self.op("ld a,0");
                self.jump_if("nz", end);
                self.op("inc a");
                self.place(end);
            }
        }
    }

    /// What needs a computation is pushed, and the registers are loaded at the
    /// end: the pairs, the bytes, which need A, and then A.
    fn arguments(&mut self, call: &Call) {
        enum Destination {
            Arg(ArgLoc),
            /// The address to call
            Target
        }
        let callee_name = match &call.callee {
            Callee::Sym(name) | Callee::At(_, name) => &**name,
            Callee::Ptr(_) => ""
        };
        let has_slots = call
            .args
            .iter()
            .any(|(_, at)| matches!(at, ArgLoc::Slot(_)));
        let is_direct = |e: &Expr| {
            // writing in a slot could change what is not read yet
            !has_slots
                && match e.width {
                    Width::B => direct_byte(e).is_some(),
                    Width::W => direct_word(e).is_some(),
                    Width::L => direct_long(e).is_some()
                }
        };

        let mut pushed: Vec<(&Expr, Destination)> = Vec::new();
        let mut direct: Vec<(&Expr, Reg)> = Vec::new();
        let target = match &call.callee {
            Callee::Ptr(target) => Some(&**target),
            _ => None
        };
        let hl = (
            ArgLoc::Reg(Reg::HL),
            target.filter(|_| call.is_through_hl())
        );
        let args = call.args.iter().map(|(e, at)| (e, at));
        for (e, at) in args.chain(hl.1.map(|target| (target, &hl.0))) {
            match at {
                ArgLoc::Reg(reg) if e.as_const().is_some() || is_direct(e) => {
                    direct.push((e, *reg));
                },
                _ => pushed.push((e, Destination::Arg(*at)))
            }
        }
        if let Some(target) = target.filter(|_| !call.is_through_hl()) {
            pushed.push((target, Destination::Target));
        }
        // the first one pushed is the last one popped: A has to be that one
        pushed.sort_by_key(|(_, to)| {
            match to {
                Destination::Arg(ArgLoc::Reg(Reg::A)) => 0,
                Destination::Arg(ArgLoc::Reg(reg)) if reg.width() == Width::B => 1,
                Destination::Arg(ArgLoc::Reg(_)) => 2,
                _ => 3
            }
        });

        // alone, it does not need the stack
        let needs_a = direct
            .iter()
            .any(|(e, reg)| e.width == Width::B && e.as_const().is_none() && *reg != Reg::A);
        if pushed.len() == 1 && !has_slots {
            let (e, to) = &pushed[0];
            match to {
                Destination::Arg(ArgLoc::Reg(reg)) if *reg != Reg::A || !needs_a => {
                    self.value(e);
                    match reg {
                        Reg::A | Reg::HL | Reg::DEHL => {},
                        Reg::DE => self.op("ex de,hl"),
                        reg if reg.width() == Width::B => {
                            self.op(format!("ld {},a", reg.name()));
                        },
                        Reg::IX | Reg::IY => {
                            self.op("push hl");
                            self.op(format!("pop {}", reg.name()));
                        },
                        reg => {
                            let (high, low) = halves(*reg);
                            self.op(format!("ld {high},h"));
                            self.op(format!("ld {low},l"));
                        }
                    }
                    self.direct_arguments(&direct);
                    return;
                },
                Destination::Target => {
                    self.word(e);
                    let n = self.calls_by_pointer + 1;
                    self.op(format!("ld ({}.__call{n}+1),hl", self.function.name));
                    self.direct_arguments(&direct);
                    return;
                },
                _ => {}
            }
        }

        for (e, _) in &pushed {
            self.value(e);
            match e.width {
                Width::B => self.op("push af"),
                Width::W => self.op("push hl"),
                Width::L => self.push_long()
            }
        }
        let mut a_is_pushed = false;
        for (e, to) in pushed.iter().rev() {
            match to {
                Destination::Target => {
                    // the calls of the arguments already have their number
                    let n = self.calls_by_pointer + 1;
                    self.op("pop hl");
                    self.op(format!("ld ({}.__call{n}+1),hl", self.function.name));
                },
                Destination::Arg(ArgLoc::Slot(i)) => {
                    let slot = slot_name(callee_name, *i);
                    if e.width == Width::B {
                        self.op("pop af");
                        self.op(format!("ld ({slot}),a"));
                    }
                    else {
                        self.op("pop hl");
                        self.op(format!("ld ({slot}),hl"));
                    }
                    if e.width == Width::L {
                        self.op("pop hl");
                        self.op(format!("ld ({slot}+2),hl"));
                    }
                },
                Destination::Arg(ArgLoc::Reg(Reg::A)) => a_is_pushed = true,
                Destination::Arg(ArgLoc::Reg(reg)) if e.width == Width::B => {
                    self.op("pop af");
                    self.op(format!("ld {},a", reg.name()));
                },
                Destination::Arg(ArgLoc::Reg(Reg::DEHL)) => self.ops("pop hl|pop de"),
                Destination::Arg(ArgLoc::Reg(reg)) => self.op(format!("pop {}", reg.name()))
            }
        }
        self.direct_arguments(&direct);
        if a_is_pushed {
            self.op("pop af");
        }
    }

    fn direct_arguments(&mut self, direct: &[(&Expr, Reg)]) {
        for (e, _) in direct.iter().filter(|(e, _)| e.width == Width::L) {
            self.long(e);
        }
        for (e, reg) in direct.iter().filter(|(e, _)| e.width == Width::W) {
            let operand = direct_word(e).expect("checked");
            self.op(format!("ld {},{operand}", reg.name()));
        }
        for (e, reg) in direct.iter().filter(|(e, _)| e.width == Width::B) {
            if *reg == Reg::A {
                continue;
            }
            if let Some(v) = e.as_const() {
                self.op(format!("ld {},{v}", reg.name()));
            }
            else {
                self.byte(e);
                self.op(format!("ld {},a", reg.name()));
            }
        }
        if let Some((e, _)) = direct.iter().find(|(_, reg)| *reg == Reg::A) {
            self.byte(e);
        }
    }
}

fn shift_routine(op: BinOp) -> &'static str {
    match op {
        BinOp::Shl => "__rt_shl32",
        BinOp::Shr { signed: true } => "__rt_shrs32",
        _ => "__rt_shru32"
    }
}

/// The word that 32 bits come from
fn as_word(e: &Expr, signed: bool) -> Option<Expr> {
    match &e.kind {
        Const(v) if signed => {
            (Width::W.signed(*v) == Width::L.signed(*v)).then(|| constant(Width::W, *v as i64))
        },
        Const(v) => (*v <= 0xFFFF).then(|| constant(Width::W, *v as i64)),
        SExt(a) if signed => Some(resize((**a).clone(), Width::W, true)),
        ZExt(a) if !signed || a.width == Width::B => Some(resize((**a).clone(), Width::W, false)),
        _ => None
    }
}

fn logic_name(op: BinOp) -> &'static str {
    match op {
        BinOp::And => "and",
        BinOp::Or => "or",
        _ => "xor"
    }
}

/// As the optimiser sees them
fn registers(reg: Reg) -> Regs {
    match reg {
        Reg::A => machine::A,
        Reg::B => machine::B,
        Reg::C => machine::C,
        Reg::D => machine::D,
        Reg::E => machine::E,
        Reg::H => machine::H,
        Reg::L => machine::L,
        Reg::BC => machine::B | machine::C,
        Reg::DE => machine::D | machine::E,
        Reg::HL => machine::H | machine::L,
        Reg::IX => machine::IX,
        Reg::IY => machine::IY,
        Reg::DEHL => machine::D | machine::E | machine::H | machine::L
    }
}

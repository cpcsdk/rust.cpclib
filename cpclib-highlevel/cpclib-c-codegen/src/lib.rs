//! From the intermediate representation to a BASM source.
//!
//! A byte is computed in A, and a word in HL. The second operand is in DE or C,
//! or is used where it is. As first written, nothing else is in the registers:
//! [`optimise`] then moves the variables there.

mod emit;
mod function;
mod machine;
mod optimise;
pub mod runtime;
mod timing;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use cpclib_c_front::inline::called;
use cpclib_c_front::ir::{Cell, Data, Duration, Function, Label, Program, Stmt, Sym, Timer};
use cpclib_c_preproc::{Diagnostic, Sources};
use emit::Emitter;

/// What happens when `main` ends
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// There is nothing to come back to: wait forever
    Forever,
    /// Come back to who has called the program, such as BASIC
    Call
}

#[derive(Clone, Debug)]
pub struct Options {
    pub org: u16,
    pub start: Start,
    /// The firmware is in the middle of something: give the program the ROMs as
    /// `RUN"` does
    pub disconnect_roms: bool,
    /// The program has to load its banks: their files are this name and the number
    /// of the bank
    pub bank_files: Option<String>,
    /// Use the registers for the variables, and simplify the code
    pub optimise: bool,
    /// How many nops some assembly lasts, when it is always the same. It may end with `ret`
    /// when it is a routine.
    pub duration_of: fn(text: &str, is_routine: bool) -> Result<u32, String>
}

/// The name of the file of a bank
pub fn bank_file(name: &str, bank: u8) -> String {
    format!("{name}.{bank:02X}")
}

/// What goes in a bank of the extended memory, seen in #4000-#7fff
#[derive(Clone, Debug)]
pub struct Bank {
    pub number: u8,
    pub code: String,
    pub data: String
}

/// The source, cut where `basmopt` would have to stop
#[derive(Clone, Debug)]
pub struct Output {
    /// Code that comes from C
    pub code: String,
    /// Runtime, data and the files of the user
    pub rest: String,
    pub banks: Vec<Bank>
}

fn label(data: &Data) -> String {
    format!("{}:\n", data.sym)
}

fn write_data(out: &mut String, data: &Data) {
    if let Some(align) = data.align {
        let _ = writeln!(out, "    align {align}");
    }
    out.push_str(&label(data));
    let Some(cells) = &data.cells
    else {
        let _ = writeln!(out, "    defs {}", data.size);
        return;
    };
    let mut i = 0;
    while i < cells.len() {
        if let Cell::Addr(sym, offset) = &cells[i] {
            let _ = writeln!(out, "    dw {}", emit::address(sym, *offset));
            i += 2;
            continue;
        }
        let bytes: Vec<u8> = cells[i..]
            .iter()
            .map_while(|c| {
                match c {
                    Cell::Byte(b) => Some(*b),
                    _ => None
                }
            })
            .collect();
        i += bytes.len();
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            let zeros = rest.iter().take_while(|b| **b == 0).count();
            if zeros > 8 {
                let _ = writeln!(out, "    defs {zeros}");
                rest = &rest[zeros..];
                continue;
            }
            let (line, next) = rest.split_at(rest.len().min(16));
            let text: Vec<String> = line.iter().map(u8::to_string).collect();
            let _ = writeln!(out, "    db {}", text.join(","));
            rest = next;
        }
    }
}

/// The aligned ones come last, the biggest first, to lose less memory
fn write_all_data<'a>(out: &mut String, data: impl Iterator<Item = &'a Data>) {
    let mut data: Vec<&Data> = data.collect();
    data.sort_by_key(|d| {
        match d.align {
            None => (0, 0),
            Some(align) => (1, u16::MAX - align)
        }
    });
    for data in data {
        write_data(out, data);
    }
}

/// What the rest of the program calls instead of a function that is in a bank. The
/// arguments and the result are kept.
fn write_bank_switch(out: &mut String, function: &Function, bank: u8) {
    let name = &function.name;
    let _ = write!(
        out,
        "{name}:
    ld ({name}.__keep),a
    ld a,(__rt_bank)
    push af
    push bc
    ld a,#{bank:02x}
    call __rt_set_bank
    pop bc
    ld a,({name}.__keep)
    call {}
    ld ({name}.__keep),a
    pop af
    call __rt_set_bank
    ld a,({name}.__keep)
    ret
{name}.__keep: db 0
",
        function::banked_name(name)
    );
}

/// What is known of the calls, for the parts of the program that have an exact duration
struct Known<'a> {
    program: &'a Program,
    options: &'a Options,
    /// By label, or by address
    nops: HashMap<String, u32>
}

impl timing::Durations for Known<'_> {
    fn call(&self, target: &str) -> Result<u32, String> {
        if let Some(nops) = self.nops.get(target) {
            return Ok(*nops);
        }
        if target.starts_with("__rt_") {
            let routine = runtime::get(target).expect("a known routine");
            return (self.options.duration_of)(routine.source, true).map_err(|_| {
                let what = match target {
                    "__rt_takeover" | "__rt_release" => "taking the machine",
                    _ if target.contains("mul") => "a multiplication",
                    _ if target.contains("div") => "a division",
                    _ => "an operation of the compiler"
                };
                format!("the duration of {what} (`{target}`) depends on its values")
            });
        }
        let plain = target.strip_prefix("__banked_").unwrap_or(target);
        if let Some(f) = self.program.functions.iter().find(|f| &*f.name == plain) {
            return Err(if f.bank.is_some() {
                format!("`{}` is in a bank, which has to be connected", f.c_name)
            }
            else {
                format!(
                    "`{}` cannot always last the same: give it a duration with `__nops` to know why",
                    f.c_name
                )
            });
        }
        let external = self.program.externals.iter().find(|f| &*f.name == target);
        if let (Some(f), Some(routine)) = (external, runtime::get(target)) {
            return (self.options.duration_of)(routine.source, true)
                .map_err(|_| format!("`{}` does not always last the same", f.c_name));
        }
        Err(format!(
            "`{target}` is in assembly: give its duration with `__nops`"
        ))
    }

    fn assembly(&self, text: &str) -> Result<u32, String> {
        (self.options.duration_of)(text, false)
    }
}

/// Whether something in the program has an exact duration
fn has_timers(program: &Program) -> bool {
    program
        .functions
        .iter()
        .any(|f| f.nops.is_some() || f.body.iter().any(|s| matches!(s, Stmt::Timer(_))))
}

/// Where the part that starts at this [`Stmt::Timer`] ends
fn end_of_timer(body: &[Stmt], start: usize, timer: &Timer) -> usize {
    let after = || (start + 1..body.len()).rev();
    if let Some(end) = after().find(|i| matches!(&body[*i], Stmt::TimerEnd(id) if *id == timer.id))
    {
        return end;
    }
    // what follows a loop that never ends has been removed: it goes up to the last jump back
    let tops: Vec<Label> = body[..start]
        .iter()
        .rev()
        .map_while(|s| {
            match s {
                Stmt::Label(l) => Some(Some(*l)),
                Stmt::Line(_) => Some(None),
                _ => None
            }
        })
        .flatten()
        .collect();
    after()
        .find(|i| {
            matches!(&body[*i], Stmt::Jump(l) | Stmt::Branch { target: l, .. } if tops.contains(l))
        })
        .map_or(body.len(), |i| i + 1)
}

/// The functions called where the duration is exact
fn called_in_timers(program: &Program) -> HashSet<Sym> {
    let mut queue = Vec::new();
    for f in &program.functions {
        if f.nops.is_some() {
            queue.extend(f.calls());
        }
        for (i, stmt) in f.body.iter().enumerate() {
            if let Stmt::Timer(timer) = stmt {
                queue.extend(called(&f.body[i..end_of_timer(&f.body, i, timer)]));
            }
        }
    }
    let mut all = HashSet::new();
    while let Some(name) = queue.pop() {
        if all.contains(&name) {
            continue;
        }
        if let Some(f) = program.functions.iter().find(|f| f.name == name) {
            queue.extend(f.calls());
        }
        all.insert(name);
    }
    all
}

/// Where the user has to look when a duration is not possible
fn explain(problem: timing::Problem, function: &Function) -> Diagnostic {
    let (loc, mut message) = match problem.timer {
        Some(timer) => (timer.loc, problem.message),
        None => (function.loc, problem.message)
    };
    if let Some(line) = problem.line {
        message.push_str(&format!("\n  at {line}"));
    }
    Diagnostic::new(loc, message)
}

/// The functions called by each one come first, as the registers they modify are then
/// known. The order of the sources is kept in the result.
fn write_functions(
    program: &Program,
    sources: &Sources,
    options: &Options,
    runtime: &mut BTreeSet<&'static str>
) -> Result<Vec<function::Written>, Diagnostic> {
    let has_timers = has_timers(program);
    let steady = if has_timers {
        called_in_timers(program)
    }
    else {
        HashSet::new()
    };
    let mut durations = Known {
        program,
        options,
        nops: program
            .durations
            .iter()
            .map(|duration| {
                let target = match duration.at {
                    Some(at) => format!("#{at:04x}"),
                    None => duration.name.to_string()
                };
                // with `ret`
                (target, duration.nops + 3)
            })
            .collect()
    };
    let functions = &program.functions;
    let index: HashMap<&str, usize> = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (&*f.name, i))
        .collect();
    let gate_array = program
        .externals
        .iter()
        .any(|e| &*e.name == function::GATE_ARRAY);
    let pages: HashSet<Sym> = program
        .data
        .iter()
        .filter(|data| data.align.is_some_and(|align| align >= 256))
        .map(|data| data.sym.clone())
        .collect();
    let mut written: Vec<Option<function::Written>> = functions.iter().map(|_| None).collect();
    let mut clobbers: HashMap<Sym, machine::Regs> = HashMap::new();
    let mut seen = vec![false; functions.len()];
    let mut stack: Vec<(usize, bool)> = (0..functions.len()).rev().map(|i| (i, false)).collect();
    while let Some((i, callees_done)) = stack.pop() {
        let function = &functions[i];
        if !callees_done {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            stack.push((i, true));
            for name in function.calls() {
                if let Some(callee) = index.get(&*name) {
                    stack.push((*callee, false));
                }
            }
            continue;
        }
        let neighbours: HashSet<_> = functions
            .iter()
            .filter(|f| f.bank.is_some() && f.bank == function.bank)
            .map(|f| f.name.clone())
            .collect();
        // nothing is known inside a recursion, and to connect a bank needs registers
        let known: HashMap<Sym, machine::Regs> = functions
            .iter()
            .map(|f| {
                let direct = f.bank.is_none() || neighbours.contains(&f.name);
                let regs = clobbers.get(&f.name).copied().filter(|_| direct);
                (f.name.clone(), regs.unwrap_or(machine::ALL))
            })
            .collect();
        let result = function::generate(
            function,
            &neighbours,
            sources,
            runtime,
            function::Known {
                clobbers: &known,
                pages: &pages,
                gate_array
            },
            options.optimise,
            has_timers.then(|| {
                function::Clock {
                    durations: &durations,
                    steady: steady.contains(&function.name)
                }
            })
        )
        .map_err(|problem| explain(problem, function))?;
        if let Some(nops) = result.nops {
            // the one that is called from another bank also connects it
            let name = match function.bank {
                Some(_) => function::banked_name(&function.name),
                None => function.name.to_string()
            };
            durations.nops.insert(name, nops);
        }
        clobbers.insert(function.name.clone(), result.clobbers);
        written[i] = Some(result);
    }
    Ok(written
        .into_iter()
        .map(|w| w.expect("they are all done"))
        .collect())
}

/// Its calls are done in place: only its address needs the function
fn names_gate_array(code: &str, banks: &BTreeMap<u8, Bank>) -> bool {
    banks
        .values()
        .map(|bank| &*bank.code)
        .chain([code])
        .flat_map(str::lines)
        .filter_map(|line| line.split(';').next())
        .any(|line| line.contains(function::GATE_ARRAY))
}

/// Write the whole program
pub fn generate(
    program: &Program,
    sources: &Sources,
    options: &Options
) -> Result<Output, Diagnostic> {
    let mut runtime: BTreeSet<&'static str> = BTreeSet::new();
    let mut code = String::new();
    let _ = writeln!(code, "    org #{:04x}", options.org);

    let mut start = Emitter::default();
    let main_is_bare = program
        .functions
        .iter()
        .any(|f| &*f.name == "main" && f.bare);
    start.raw("__start:");
    let mut banks: BTreeMap<u8, Bank> = BTreeMap::new();
    for number in program
        .functions
        .iter()
        .filter_map(|f| f.bank)
        .chain(program.data.iter().filter_map(|d| d.bank))
    {
        banks.entry(number).or_insert_with(|| {
            Bank {
                number,
                code: String::new(),
                data: String::new()
            }
        });
    }
    if options.disconnect_roms {
        start.op("call #b903 ; KL_U_ROM_DISABLE");
        start.op("call #b909 ; KL_L_ROM_DISABLE");
    }
    let mut names = String::new();
    if let Some(name) = &options.bank_files
        && !banks.is_empty()
    {
        runtime.extend(["__rt_set_bank", "__rt_load", "__rt_missing"]);
        for number in banks.keys() {
            start.op(format!("ld a,#{number:02x}"));
            start.op("call __rt_set_bank");
            start.op(format!("ld hl,__rt_bank_{number:02x}"));
            start.op("ld de,#4000");
            start.op("call __rt_load");
            start.op("ld a,h");
            start.op("or l");
            start.op("jp z,__rt_missing");
            let file = bank_file(name, *number);
            let _ = writeln!(names, "__rt_bank_{number:02x}: db \"{file}\", 0");
        }
        start.op("ld a,#c0");
        start.op("call __rt_set_bank");
    }
    if main_is_bare {
        start.op("call __rt_own_machine");
        runtime.insert("__rt_own_machine");
    }
    match options.start {
        Start::Call if !main_is_bare => start.op("jp main"),
        _ => {
            start.op("call main");
            start.raw("__end:");
            start.op("jr __end");
        }
    }
    code.push_str(&start.text);

    let written = write_functions(program, sources, options, &mut runtime)?;
    for (function, written) in program.functions.iter().zip(&written) {
        match function.bank {
            Some(bank) => banks.get_mut(&bank).unwrap().code.push_str(&written.text),
            None => code.push_str(&written.text)
        }
    }

    let mut rest = names;
    for function in &program.functions {
        if let Some(bank) = function.bank {
            runtime.insert("__rt_set_bank");
            write_bank_switch(&mut rest, function, bank);
        }
    }
    for external in &program.externals {
        if let Some(routine) = runtime::get(&external.name)
            && (external.firmware || !routine.firmware)
            && (routine.name != function::GATE_ARRAY || names_gate_array(&code, &banks))
        {
            runtime.insert(routine.name);
        }
    }
    rest.push_str(&runtime::source(&runtime));
    write_all_data(&mut rest, program.data.iter().filter(|d| d.bank.is_none()));
    for bank in banks.values_mut() {
        let data = program.data.iter().filter(|d| d.bank == Some(bank.number));
        write_all_data(&mut bank.data, data);
    }
    for (function, written) in program.functions.iter().zip(&written) {
        rest.push_str(&function::variables(function, &written.gone));
    }
    for file in &program.asm_files {
        let _ = writeln!(rest, "    include \"{}\"", path_in_basm(file));
    }
    let has_timers = has_timers(program);
    for Duration { name, nops, .. } in program
        .durations
        .iter()
        .filter(|d| d.at.is_none() && !d.is_trusted)
    {
        let _ = writeln!(
            rest,
            "    assert countnops({name}, {name}.end) == {nops}, \"{name} does not last {nops} \
             nops as its declaration says\""
        );
        if has_timers {
            let _ = writeln!(
                rest,
                "    assert peek({name}.end) == #c9, \"{name}.end is not on the `ret` that ends \
                 {name}: its duration in the C code would be wrong\""
            );
        }
    }
    Ok(Output {
        code,
        rest,
        banks: banks.into_values().collect()
    })
}

/// A path inside a BASM string, where `\` starts an escape sequence. An absolute path of
/// Windows is given as `\\?\C:\...`, and `/` is only allowed without this prefix.
pub fn path_in_basm(path: &str) -> String {
    path_for(path, cfg!(windows))
}

fn path_for(path: &str, windows: bool) -> String {
    if !windows {
        return path.replace('\\', r"\\").replace('"', "\\\"");
    }
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
    };
    path.replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::path_for;

    #[test]
    fn paths_of_the_assembly_files() {
        assert_eq!(path_for(r"\\?\C:\a b\x.asm", true), "C:/a b/x.asm");
        assert_eq!(path_for(r"D:\x.asm", true), "D:/x.asm");
        assert_eq!(path_for(r"\\?\UNC\pc\d\x.asm", true), "//pc/d/x.asm");
        assert_eq!(path_for("/tmp/x.asm", false), "/tmp/x.asm");
        assert_eq!(path_for(r#"/a\b"c.asm"#, false), r#"/a\\b\"c.asm"#);
    }
}

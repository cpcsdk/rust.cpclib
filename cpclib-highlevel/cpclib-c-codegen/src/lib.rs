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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use cpclib_c_front::ir::{Cell, Data, Function, Program, Sym};
use cpclib_c_preproc::Sources;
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
    pub optimise: bool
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

/// The functions called by each one come first, as the registers they modify are then
/// known. The order of the sources is kept in the result.
fn write_functions(
    program: &Program,
    sources: &Sources,
    options: &Options,
    runtime: &mut BTreeSet<&'static str>
) -> Vec<function::Written> {
    let functions = &program.functions;
    let index: HashMap<&str, usize> = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (&*f.name, i))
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
            &known,
            options.optimise
        );
        clobbers.insert(function.name.clone(), result.clobbers);
        written[i] = Some(result);
    }
    written
        .into_iter()
        .map(|w| w.expect("they are all done"))
        .collect()
}

/// Write the whole program
pub fn generate(program: &Program, sources: &Sources, options: &Options) -> Output {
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

    let written = write_functions(program, sources, options, &mut runtime);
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
    for (name, nops) in &program.durations {
        let _ = writeln!(
            rest,
            "    assert countnops({name}, {name}.end) == {nops}, \"{name} does not last {nops} \
             nops as its declaration says\""
        );
    }
    Output {
        code,
        rest,
        banks: banks.into_values().collect()
    }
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

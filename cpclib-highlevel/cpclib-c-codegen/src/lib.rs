//! From the intermediate representation to a BASM source.
//!
//! A byte is computed in A, and a word in HL. The second operand is in DE or C,
//! or is used where it is. No other register lives from one expression to the
//! next, so a call may destroy everything.

mod emit;
mod function;
pub mod runtime;

use std::collections::BTreeSet;
use std::fmt::Write;

use cpclib_c_front::ir::{Cell, Data, Program};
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
    pub start: Start
}

/// The source, cut where the peephole optimiser has to stop
#[derive(Clone, Debug)]
pub struct Output {
    /// Code that comes from C
    pub code: String,
    /// Runtime, data and the files of the user
    pub rest: String
}

fn label(data: &Data) -> String {
    format!("{}:\n", data.sym)
}

fn write_data(out: &mut String, data: &Data) {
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

    for function in &program.functions {
        code.push_str(&function::generate(function, sources, &mut runtime));
    }

    let mut rest = String::new();
    for external in &program.externals {
        if let Some(routine) = runtime::get(&external.name) {
            runtime.insert(routine.name);
        }
    }
    rest.push_str(&runtime::source(&runtime));
    for data in &program.data {
        write_data(&mut rest, data);
    }
    for function in &program.functions {
        rest.push_str(&function::variables(function));
    }
    for file in &program.asm_files {
        let _ = writeln!(rest, "    include \"{file}\"");
    }
    for (name, nops) in &program.durations {
        let _ = writeln!(
            rest,
            "    assert countnops({name}, {name}.end) == {nops}, \"{name} does not last {nops} \
             nops as its declaration says\""
        );
    }
    Output { code, rest }
}

//! Compile C, assemble it with BASM, and run it on a Z80.
#![allow(dead_code)]

use camino::Utf8PathBuf;
use camino_tempfile::tempdir;
use cpclib_cc::{Error, Options, build};
use iz80::{Cpu, Machine, PlainMachine, Reg8, Reg16};

const ORG: u16 = 0x4000;
const TXT_OUTPUT: u16 = 0xBB5A;
/// `out(x)`: give a value to the test
const OUT: u16 = 0xBE00;

pub const PRELUDE: &str = "\
#include <cpc/types.h>
extern void out(u16 value __reg(hl)) __at(0xBE00);
";

/// BASM needs a big stack
pub fn with_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}

#[derive(Debug, Default, PartialEq)]
pub struct Run {
    /// What was given to `out`
    pub values: Vec<u16>,
    /// What was printed
    pub text: String
}

/// The first file is the C one
pub fn compile(
    files: &[(&str, &str)],
    optimise: bool,
    evaluate: bool
) -> Result<(Vec<u8>, String), Error> {
    let dir = tempdir().unwrap();
    for (name, content) in files {
        fs_err::write(dir.path().join(name), content).unwrap();
    }
    let inputs: Vec<Utf8PathBuf> = files
        .iter()
        .filter(|(name, _)| name.ends_with(".c"))
        .map(|(name, _)| dir.path().join(name))
        .collect();
    let output = dir.path().join("out.bin");
    build(
        &Options {
            inputs,
            optimise,
            evaluate,
            ..Default::default()
        },
        &output
    )?;
    Ok((
        fs_err::read(&output).unwrap(),
        fs_err::read_to_string(output.with_extension("asm")).unwrap()
    ))
}

pub fn execute(code: &[u8]) -> Run {
    execute_with(code, None)
}

/// With an interrupt every `period` instructions, when they are enabled
pub fn execute_with(code: &[u8], period: Option<usize>) -> Run {
    let mut machine = PlainMachine::new();
    for (i, byte) in code.iter().enumerate() {
        machine.poke(ORG + i as u16, *byte);
    }
    machine.poke(TXT_OUTPUT, 0xC9);
    // ei : ret, for the interrupts of the firmware
    machine.poke16(0x38, 0xC9FB);
    machine.poke(OUT, 0xC9);
    let mut cpu = Cpu::new_z80();
    let stack = 0xBFF0;
    cpu.registers().set_pc(ORG);
    cpu.registers().set16(Reg16::SP, stack);
    // it returns to 0
    machine.poke16(stack, 0);

    let mut run = Run::default();
    for step in 1..20_000_000 {
        // not where the harness watches: it would see the same call twice
        let watched = matches!(cpu.registers().pc(), TXT_OUTPUT | OUT);
        cpu.signal_interrupt(!watched && period.is_some_and(|period| step % period == 0));
        match cpu.registers().pc() {
            0 => {
                assert_eq!(
                    cpu.registers().get16(Reg16::SP),
                    stack + 2,
                    "the stack is not balanced"
                );
                return run;
            },
            TXT_OUTPUT => run.text.push(cpu.registers().get8(Reg8::A) as char),
            OUT => {
                run.values.push(cpu.registers().get16(Reg16::HL));
                // nothing is kept by a call
                for reg in [Reg16::AF, Reg16::BC, Reg16::DE, Reg16::HL] {
                    cpu.registers().set16(reg, 0xA55A);
                }
            },
            _ => {}
        }
        cpu.execute_instruction(&mut machine);
    }
    panic!("the program does not end");
}

/// With and without the peephole rules, and the evaluation of calls
pub fn run_files(files: &[(&str, &str)]) -> Run {
    let files: Vec<(String, String)> = files
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    with_stack(move || {
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (&**a, &**b)).collect();
        let mut runs = [(false, false), (true, false), (true, true)].map(|(optimise, evaluate)| {
            let (code, asm) = compile(&files, optimise, evaluate).unwrap_or_else(|e| panic!("{e}"));
            (execute(&code), asm)
        });
        assert_eq!(
            runs[0].0, runs[1].0,
            "the optimiser changes the result:\n{}",
            runs[1].1
        );
        assert_eq!(
            runs[0].0, runs[2].0,
            "the evaluation of calls changes the result:\n{}",
            runs[2].1
        );
        std::mem::take(&mut runs[0].0)
    })
}

pub fn run(source: &str) -> Run {
    run_files(&[("test.c", &format!("{PRELUDE}{source}"))])
}

/// The values given to `out` by the body of `main`, after some declarations
pub fn values(declarations: &str, body: &str) -> Vec<u16> {
    run(&format!("{declarations}\nvoid main(void) {{\n{body}\n}}\n")).values
}

/// The error of a program that cannot be compiled
pub fn error(source: &str) -> String {
    let source = format!("{PRELUDE}{source}");
    with_stack(move || {
        match compile(&[("test.c", &source)], false, true) {
            Ok((_, asm)) => panic!("this should be refused:\n{asm}"),
            Err(Error::Source(message)) => message,
            Err(other) => panic!("the C compiler should have refused it, not {other}")
        }
    })
}

/// What is said of a program that is accepted
pub fn warnings(source: &str) -> String {
    let source = format!("{PRELUDE}{source}");
    with_stack(move || {
        let dir = tempdir().unwrap();
        let input = dir.path().join("test.c");
        fs_err::write(&input, source).unwrap();
        let options = Options {
            inputs: vec![input],
            ..Default::default()
        };
        build(&options, &dir.path().join("test.bin"))
            .unwrap_or_else(|e| panic!("{e}"))
            .warnings
            .concat()
    })
}

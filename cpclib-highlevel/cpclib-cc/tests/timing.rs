//! `__exact`, `__wait` and `__nops`. The time is measured on the simulated Z80, with the
//! durations of a CPC written here, and not those of the compiler.

mod common;

use common::{PRELUDE, compile, error, with_stack};
use iz80::{Cpu, Machine, PlainMachine, Reg8, Reg16};

/// `mark()`: tell the time. `input()`: a number the compiler cannot know.
const TOOLS: &str = "
extern void mark(void) __at(0xBE10) __nops(0) __clobbers(af);
extern u8 input(void) __at(0xBE20) __nops(0) __clobbers(af);
";
const MARK: u16 = 0xBE10;
const INPUT: u16 = 0xBE20;
/// An assembly file that may be included
const INK: &str = "set_ink: ld bc,#7f10 : out (c),c : out (c),a\n.end ret\n";

/// How many nops the instruction at this address lasts. `jumps` is for the conditional ones.
fn nops(memory: &mut PlainMachine, pc: u16, jumps: bool) -> u64 {
    #[rustfmt::skip]
    const FIRST: [u8; 64] = [
        1, 3, 2, 2, 1, 1, 2, 1,  1, 3, 2, 2, 1, 1, 2, 1,
        3, 3, 2, 2, 1, 1, 2, 1,  3, 3, 2, 2, 1, 1, 2, 1,
        2, 3, 5, 2, 1, 1, 2, 1,  2, 3, 5, 2, 1, 1, 2, 1,
        2, 3, 4, 2, 3, 3, 3, 1,  2, 3, 4, 2, 1, 1, 2, 1
    ];
    #[rustfmt::skip]
    const LAST: [u8; 64] = [
        2, 3, 3, 3, 3, 4, 2, 4,  2, 3, 3, 0, 3, 5, 2, 4,
        2, 3, 3, 3, 3, 4, 2, 4,  2, 1, 3, 3, 3, 0, 2, 4,
        2, 3, 3, 6, 3, 4, 2, 4,  2, 1, 3, 1, 3, 0, 2, 4,
        2, 3, 3, 1, 3, 4, 2, 4,  2, 2, 3, 1, 3, 0, 2, 4
    ];
    let code = memory.peek(pc);
    let next = memory.peek(pc.wrapping_add(1));
    let extra = match code {
        0x10 | 0x20 | 0x28 | 0x30 | 0x38 => jumps as u8,
        _ if code & 0xC7 == 0xC0 || code & 0xC7 == 0xC4 => 2 * jumps as u8,
        _ => 0
    };
    let base = match (code, next) {
        (0xCB, 0x40..0x80) if next & 7 == 6 => 3,
        (0xCB, _) if next & 7 == 6 => 4,
        (0xCB, _) => 2,
        (0xED, 0xB0 | 0xB8) => 5 + jumps as u8,
        (0xED, 0xA0 | 0xA8) => 5,
        (0xED, 0x40..0x80) => {
            match next & 7 {
                0..3 => 4,
                3 => 6,
                4..7 => 2,
                _ => 3
            }
        },
        (0xDD | 0xFD, 0x21 | 0xE1) => 4,
        (0xDD | 0xFD, 0xE5 | 0x22 | 0x2A) => 5 + (next != 0xE5) as u8,
        // the halves of IX and IY: `inc`, `dec`, `ld` and the computations
        (0xDD | 0xFD, 0x24 | 0x25 | 0x2C | 0x2D) => 2,
        (0xDD | 0xFD, 0x26 | 0x2E) => 3,
        (0xDD | 0xFD, 0x40..0xC0) if next & 7 != 6 && !(0x70..0x78).contains(&next) => 2,
        (0xDD | 0xFD | 0xED, _) => panic!("{code:02x} {next:02x} has no duration here"),
        (..0x40, _) => FIRST[code as usize],
        (0x40..0xC0, _) => {
            let in_memory = code & 7 == 6 || (0x70..0x78).contains(&code);
            1 + (in_memory && code != 0x76) as u8
        },
        _ => LAST[code as usize - 0xC0]
    };
    (base + extra) as u64
}

/// The time of each `mark()`
fn times(code: &[u8], inputs: &[u8]) -> Vec<u64> {
    execute(code, inputs).0
}

/// The time of each `mark()`, and what is given to `out`
fn execute(code: &[u8], inputs: &[u8]) -> (Vec<u64>, Vec<u16>) {
    let mut machine = PlainMachine::new();
    for (i, byte) in code.iter().enumerate() {
        machine.poke(0x4000 + i as u16, *byte);
    }
    for hook in [MARK, INPUT, 0xBE00] {
        machine.poke(hook, 0xC9);
    }
    let mut cpu = Cpu::new_z80();
    cpu.registers().set_pc(0x4000);
    cpu.registers().set16(Reg16::SP, 0xBFF0);
    machine.poke16(0xBFF0, 0);
    let (mut time, mut marks, mut results) = (0, Vec::new(), Vec::new());
    let mut inputs = inputs.iter().cycle();
    for _ in 0..3_000_000 {
        let pc = cpu.registers().pc();
        match pc {
            0 => return (marks, results),
            0xBE00 => results.push(cpu.registers().get16(Reg16::HL)),
            MARK => {
                marks.push(time);
                cpu.registers().set16(Reg16::AF, 0xA55A);
            },
            INPUT => cpu.registers().set8(Reg8::A, *inputs.next().unwrap()),
            _ => {}
        }
        // does it jump, whatever its size
        let sp = cpu.registers().get16(Reg16::SP);
        cpu.execute_instruction(&mut machine);
        let (after, moved) = (cpu.registers().pc(), cpu.registers().get16(Reg16::SP) != sp);
        let jumps = match machine.peek(pc) {
            code if code & 0xC7 == 0xC0 || code & 0xC7 == 0xC4 => moved,
            0xED => after == pc,
            _ => after != pc.wrapping_add(2)
        };
        time += nops(&mut machine, pc, jumps);
    }
    panic!("the program does not end");
}

/// The time between the marks, with and without the optimiser, and for several inputs
#[track_caller]
fn check(source: &str, expected: &[u64]) {
    check_with(source, &[("ink.asm", INK)], expected);
}

/// With these assembly files
#[track_caller]
fn check_with(source: &str, files: &[(&str, &str)], expected: &[u64]) {
    // the last call would be a jump
    let source = source
        .trim_end()
        .strip_suffix('}')
        .expect("the end of `main`");
    let source = format!("{PRELUDE}{TOOLS}{source} out(0); }}");
    for optimise in [false, true] {
        let mut all = vec![("test.c".to_owned(), source.clone())];
        all.extend(files.iter().map(|(n, t)| (n.to_string(), t.to_string())));
        let (code, asm) = with_stack(move || {
            let all: Vec<_> = all.iter().map(|(n, t)| (n.as_str(), t.as_str())).collect();
            compile(&all, optimise, optimise).unwrap_or_else(|e| panic!("{e}"))
        });
        for inputs in [
            &[0][..],
            &[1],
            &[2, 7],
            &[255, 0, 3],
            &[128, 200, 1, 0, 64],
            &[10, 5]
        ] {
            let marks = times(&code, inputs);
            let between: Vec<u64> = marks.windows(2).map(|w| w[1] - w[0]).collect();
            // `ret` and `call`, outside of what is measured
            let expected: Vec<u64> = expected.iter().map(|n| n + 8).collect();
            assert_eq!(between, expected, "{inputs:?} optimised: {optimise}\n{asm}");
        }
    }
}

#[track_caller]
fn refused(source: &str, expected: &str) {
    let message = error(&format!("{TOOLS}{source}"));
    assert!(
        message.contains(expected),
        "`{expected}` is not in:\n{message}"
    );
}

#[test]
fn all_the_waits() {
    let lengths: Vec<u64> = (1..140)
        .chain([
            1031, 1032, 1033, 2072, 2073, 2074, 2075, 3000, 19968, 65535, 262144
        ])
        .collect();
    let body: String = lengths
        .iter()
        .map(|n| format!("mark(); __wait({n});\n"))
        .collect();
    check(&format!("void main(void) {{ {body} mark(); }}"), &lengths);
}

#[test]
fn the_sides_of_a_condition() {
    check(
        "volatile u8 a, b; u16 total;
         void main(void) {
            a = input(); b = input();
            mark();
            __exact(200) {
                if (a) total += 3;
                if (a > 5 && b < 3) { total *= 2; if (b) a = 1; else b = 2; } else total++;
                total = b ? total + 1 : 0;
                switch (a) { case 1: b = 3; break; case 2: case 200: total = 5; default: a++; }
            }
            mark();
            __exact(100) { if (!b) { if (a == 3) goto out; total = 7; } out: total++; }
            mark();
         }",
        &[200, 100]
    );
}

#[test]
fn the_turns_of_a_loop() {
    // `mark()` is in the 100 nops
    for (source, turns) in [
        (
            "u8 i = 0;
             __exact(100) do { mark(); table[i & 7] = i; if (a == i) table[0]++; i++; } while (i != 10);",
            10
        ),
        (
            "u8 i = 20;
             __exact(100) while (1) {
                mark();
                if (i == a) { a = 0; continue; }
                if (!--i) break;
                table[i & 7] += a;
             }",
            0
        ),
        (
            "__exact(100) for (u16 i = 0; i < 300; i++) {
                mark();
                if (a & 1) table[i & 7] = 3; else if (a == 200) break;
             }",
            0
        )
    ] {
        let source = format!(
            "volatile u8 a; u8 table[8]; void main(void) {{ a = input(); {source} __wait(1); }}"
        );
        for optimise in [false, true] {
            let source = format!("{PRELUDE}{TOOLS}{source}");
            let (code, asm) = with_stack(move || {
                compile(&[("test.c", &source)], optimise, optimise)
                    .unwrap_or_else(|e| panic!("{e}"))
            });
            for input in [0, 1, 3, 19, 20, 128, 200] {
                let marks = times(&code, &[input]);
                assert!(turns == 0 || marks.len() == turns);
                let same = marks.windows(2).all(|w| w[1] - w[0] == 100);
                assert!(same, "{input} optimised: {optimise} {marks:?}\n{asm}");
            }
        }
    }
}

#[test]
fn loops_inside() {
    check(
        "volatile u8 a; u8 table[40]; u16 words[10];
         void main(void) {
            a = input();
            mark();
            __exact(6000) {
                for (u8 i = 0; i < 40; i++) table[i] = i;
                for (u8 i = 10; i; i--) { if (a == i) a++; for (u8 j = 0; j < 3; j++) table[j] = a; }
            }
            mark();
            __exact(3000) { u16 *p = words; u8 n = 10; while (n--) *p++ = a; }
            mark();
            __exact(312 * 64) {
                __exact(64) for (u16 line = 0; line < 300; line++) { if (a & 1) table[3] = 2; }
            }
            mark();
         }",
        &[6000, 3000, 19968]
    );
}

#[test]
fn functions_and_assembly() {
    check(
        "volatile u8 a; u8 t[4]; u16 total;
         extern void set_ink(u8 ink __reg(a)) __clobbers(bc) __nops(11);
#include_asm \"ink.asm\"
         u8 pick(u8 x) __nops(50) { if (x > 9) return 3; if (x == 1) return a; total++; return 7; }
         u16 (*volatile by_address)(u8) ;
         void plain(u8 x) { t[1] = x; t[2] = t[1]; t[3] = x; total = x; t[0] = 1; }
         // never inlined, and made regular by itself
         void uneven(u8 x) {
            if (!x) return;
            if (x > 100) { for (u8 i = 0; i < 9; i++) total += x; return; }
            __asm
                nop
            __endasm;
         }
         void tail(u8 x) __nops(120) { if (x) a++; plain(x); }
         void main(void) {
            a = input();
            mark();
            __exact(100) { t[0] = pick(a); }
            mark();
            __exact(150) { plain(a); set_ink(a); if (a) set_ink(3); }
            mark();
            __exact(1300) { uneven(a); uneven(3); if (a) uneven(200); }
            mark();
            __exact(140) { tail(a); }
            mark();
            __exact(40) {
                __asm
                    ld hl,(total)
                    repeat 4 : inc hl : rend
                    jr z,.same
                    nop
                .same
                    ld (total),hl
                __endasm;
            }
            mark();
         }",
        &[100, 150, 1300, 140, 40]
    );
}

#[test]
fn the_library() {
    check(
        "#include <cpc/hardware.h>
         #include <string.h>
         u8 from[62], to[62], *volatile p = to; volatile u8 colour;
         void main(void) {
            colour = input();
            mark();
            __exact(420) { memcpy(p, from, sizeof from); }
            mark();
            __exact(64) { set_background(colour); }
            mark();
            __exact(150) { set_ink(BORDER, colour); set_ink(3, 0x54); write_crtc(12, 0x30); }
            mark();
            __exact(90) { write_psg(8, colour); }
            mark();
            __exact(330) { fast_copy(p, from, sizeof from); }
            mark();
         }",
        &[420, 64, 150, 90, 330]
    );
}

/// What an effect does in each line: aligned tables, pointers that move, and more variables
/// than the registers have room for
#[test]
fn an_effect() {
    let source = format!(
        "{PRELUDE}{TOOLS}
         #include <cpc/hardware.h>
         __align(256) static u8 curve[256], next[256];
         static u8 row[64]; u8 *moving; volatile u8 start;
         static const u8 picture[4] = {{1, 2, 3, 4}};
         void main(void) {{
            for (u16 i = 0; i < 256; i++) {{ curve[i] = i & 15; next[i] = i + 3; }}
            start = input();
            u8 first = start, second = start + 64, colour = 0x40;
            moving = row + 8;
            mark();
            __exact(160) for (u8 y = 20; y; y--) {{
                u8 *p = row + curve[first] + curve[second];
                *p++ = picture[0]; *p++ = picture[1]; *p = picture[2];
                first++; second += 2;
                gate_array(colour);
            }}
            mark();
            __exact(200) {{
                u8 *q = &curve[start];
                *q = next[*q];
                *--moving = first; *--moving = second; *++moving = colour;
            }}
            mark();
            for (u8 i = 0; i < 40; i++) out(row[i]);
            out(first); out(second); out(moving - row); out(curve[start]);
         }}"
    );
    for optimise in [false, true] {
        let source = source.clone();
        let (code, asm) = with_stack(move || {
            compile(&[("test.c", &source)], optimise, optimise).unwrap_or_else(|e| panic!("{e}"))
        });
        for start in [0, 7, 200, 255] {
            let mut row = [0; 40];
            for y in 0..20 {
                let place = (start + y) % 256 % 16 + (start + 64 + 2 * y) % 256 % 16;
                row[place..place + 3].copy_from_slice(&[1, 2, 3]);
            }
            let (first, second) = ((start + 20) as u8 as u16, (start + 104) as u8 as u16);
            (row[7], row[6]) = (0x40, second);
            let mut expected = row.to_vec();
            expected.extend([first, second, 7, start as u16 % 16 + 3]);
            let (marks, values) = execute(&code, &[start as u8]);
            assert_eq!(values, expected, "{start} optimised: {optimise}\n{asm}");
            assert_eq!(marks[2] - marks[1], 200 + 8, "{asm}");
        }
    }
}

#[test]
fn routines_with_loops() {
    let program = |nops: u32, end: &str| {
        (
            format!(
                "extern void wait(void) __clobbers(bc) __nops({nops});\n#include_asm \"wait.asm\"
                 void main(void) {{ mark(); __exact(100) {{ wait(); }} mark(); }}"
            ),
            format!("wait: ld b,10\n.again djnz .again\n{end}\n")
        )
    };
    // BASM would only count one turn
    for nops in [5, 6, 41] {
        let (source, asm) = program(nops, ".end ret");
        let source = format!("{PRELUDE}{TOOLS}{source}");
        let result =
            with_stack(move || compile(&[("test.c", &source), ("wait.asm", &asm)], true, true));
        let message = result.expect_err("its loop is not counted").to_string();
        assert!(
            message.contains("cannot be verified up to its `.end`"),
            "{message}"
        );
    }
    // trusted, and right
    let (source, asm) = program(41, " ret");
    check_with(&source, &[("wait.asm", &asm)], &[100]);
}

#[test]
fn what_cannot_be_exact() {
    for (body, expected) in [
        (
            "__exact(10) { a = b * 3; b = a + 2; c = 4; }",
            "more than 10"
        ),
        ("__exact(4) for (;;) { a++; }", "a turn of this loop lasts"),
        ("__exact(900) { while (a) b++; }", "number of turns"),
        ("__exact(900) { c = c / b; }", "a division"),
        ("__exact(900) { f(); }", "`f` cannot always last the same"),
        (
            "__exact(900) { g(); }",
            "`g` is in assembly: give its duration"
        ),
        ("__exact(900) { __bare_metal { } }", "taking the machine"),
        ("__exact(900) { while (1) { } }", "not known"),
        (
            "__exact(900) { for (u16 i = 0; i < 20000; i++) __wait(262144); }",
            "it is too long"
        ),
        (
            "__exact(900) { __asm call g\n __endasm; }",
            "is not measured"
        ),
        ("__exact(900) { return; }", "leaves an `__exact` block"),
        (
            "for (;;) { __exact(900) { break; } }",
            "leaves an `__exact` block"
        ),
        ("__exact(900) { goto out; } out: ;", "an `__exact` block"),
        ("in: __exact(900) for (;;) goto in;", "an `__exact` block"),
        (
            "switch (a) { __exact(9) { case 1: ; } }",
            "enters an `__exact` block"
        ),
        ("__exact(0) { }", "a duration is a number of nops"),
        ("__exact(a) { }", "a constant is expected"),
        ("__exact(9) a = 1;", "a loop is expected"),
        ("__wait(-1);", "a duration is a number of nops")
    ] {
        refused(
            &format!(
                "volatile u8 a, b; u16 c; u8 t[3]; extern void g(void);
                 void f(void) {{
                    if (a) for (u8 i = 0; i < b; i++) t[i] = b;
                    __asm nop\n __endasm;
                 }}
                 void main(void) {{ {body} }}"
            ),
            expected
        );
    }
    refused(
        "volatile u8 a; void f(void) __nops(5) { a++; } void main(void) { f(); }",
        "this function lasts"
    );
    // the C code would count 3 nops more
    let source = format!(
        "{PRELUDE}extern void set_ink(u8 i __reg(a)) __nops(14);\n#include_asm \"ink.asm\"
         void main(void) {{ __exact(50) {{ set_ink(3); }} }}"
    );
    let ink = "set_ink: ld bc,#7f10 : out (c),c : out (c),a : ret\n.end\n nop\n";
    let result = with_stack(move || compile(&[("test.c", &source), ("ink.asm", ink)], true, true));
    let message = result.expect_err("the `ret` is counted twice").to_string();
    assert!(
        message.contains("set_ink.end is not on the `ret`"),
        "{message}"
    );
}

/// Random programs
struct Random {
    state: u32,
    /// Loops around the statement
    depth: usize,
    nb_loops: usize
}

impl Random {
    fn below(&mut self, n: u32) -> u32 {
        self.state = self.state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (self.state >> 16) % n
    }

    fn pick<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len() as u32) as usize]
    }

    fn value(&mut self) -> String {
        let simple = [
            "a", "b", "x", "y", "w", "l", "t[1]", "t[y & 7]", "h[x & 3]", "3", "200", "1000"
        ];
        let (one, two) = (self.pick(&simple), self.pick(&simple));
        match self.below(4) {
            0 => one.into(),
            1 => format!("({one} {} 2)", self.pick(&["*", "/", "<<"])),
            _ => format!("({one} {} {two})", self.pick(&["+", "-", "&", "|", "^"]))
        }
    }

    fn condition(&mut self) -> String {
        let (one, two) = (self.value(), self.value());
        let test = format!("{one} {} {two}", self.pick(&["<", ">", "==", "!=", ">="]));
        match self.below(4) {
            0 => format!("{test} && {}", self.value()),
            1 => format!("{test} || {}", self.value()),
            _ => test
        }
    }

    fn block(&mut self, size: u32) -> String {
        let n = 1 + self.below(size);
        (0..n).map(|_| self.statement(size / 2)).collect()
    }

    fn statement(&mut self, size: u32) -> String {
        let kind = if size == 0 { 0 } else { self.below(10) };
        match kind {
            5 => format!("if ({}) {{ {} }}\n", self.condition(), self.block(size)),
            6 => {
                let (test, yes, no) = (self.condition(), self.block(size), self.block(size));
                format!("if ({test}) {{ {yes} }} else {{ {no} }}\n")
            },
            7 if self.depth < 2 => {
                self.depth += 1;
                self.nb_loops += 1;
                let (i, n) = (self.nb_loops, 1 + self.below(6));
                let body = self.block(size);
                self.depth -= 1;
                match self.below(4) {
                    0 => format!("for (u8 i{i} = 0; i{i} < {n}; i{i}++) {{ {body} x += i{i}; }}\n"),
                    1 => format!("for (u8 i{i} = {n}; i{i}; i{i}--) {{ {body} }}\n"),
                    2 => {
                        format!(
                            "{{ u16 i{i} = 0; do {{ {body} i{i} += 3; }} while (i{i} < {}); }}\n",
                            n * 3
                        )
                    },
                    _ => format!("{{ u8 i{i} = {n}; while (i{i}--) {{ {body} w ^= i{i}; }} }}\n")
                }
            },
            8 => {
                let (value, one, two) = (self.value(), self.block(size), self.block(size));
                let end = self.pick(&["break;", ""]);
                format!(
                    "switch ((u8)({value}) & 3) {{ case 0: {one} {end} case 2: {two} break; default: x++; }}\n"
                )
            },
            9 => {
                format!(
                    "x = {}({});\n",
                    self.pick(&["small", "timed"]),
                    self.value()
                )
            },
            _ => {
                let to = self.pick(&["a", "x", "y", "w", "l", "t[2]", "t[x & 7]", "h[y & 3]", "b"]);
                format!("{to} {} {};\n", self.pick(&["=", "+=", "^="]), self.value())
            }
        }
    }
}

/// `CPCC_SEEDS` programs, from the number `first` and, if it is there, `CPCC_FIRST`
fn random_programs(first: u32) {
    let number = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<u32>().ok());
    let count = number("CPCC_SEEDS").unwrap_or(3);
    let first = first + number("CPCC_FIRST").unwrap_or(0);
    for seed in first..first + count {
        let mut random = Random {
            state: seed.wrapping_mul(7919),
            depth: 0,
            nb_loops: 0
        };
        let (body, turn) = (random.block(8), random.block(4));
        let source = |exact: bool| {
            let time = |n: u32| {
                if exact {
                    format!("__exact({n})")
                }
                else {
                    String::new()
                }
            };
            format!(
                "{PRELUDE}{TOOLS}volatile u8 a, b; u8 t[8]; u16 h[4];
u8 small(u8 n) {{ if (n & 1) return n + 3; return n; }}
u8 timed(u16 n) {} {{ if (n > 300) {{ t[3]++; return a; }} return n >> 1; }}
void main(void) {{
    a = input(); b = input(); u8 x = input(), y = 4; u16 w = input() * 2; u32 l = a + 70000;
    mark();
    {} {{ {body} }}
    mark();
    u8 turns = 1 + (a & 7);
    {} for (;;) {{ mark(); if (!turns--) break; {turn} }}
    mark();
    out(x); out(y); out(w); out(l); out(l >> 16); out(a); out(b);
    for (u8 i = 0; i < 8; i++) out(t[i]);
    for (u8 i = 0; i < 4; i++) out(h[i]);
}}",
                if exact { "__nops(150)" } else { "" },
                time(200_000),
                time(60_000)
            )
        };
        for optimise in [false, true] {
            let (timed, free) = (source(true), source(false));
            let (timed, free) = with_stack(move || {
                [timed, free]
                    .map(|source| {
                        compile(&[("test.c", &source)], optimise, optimise)
                            .unwrap_or_else(|e| panic!("seed {seed}: {e}\n{source}"))
                    })
                    .into()
            });
            for inputs in [
                &[0, 1, 2, 3][..],
                &[255, 3, 130, 7],
                &[1, 200, 0, 90],
                &[6, 0, 33, 255]
            ] {
                let (marks, results) = execute(&timed.0, inputs);
                assert_eq!(
                    results,
                    execute(&free.0, inputs).1,
                    "seed {seed} {inputs:?} optimised: {optimise}\n{}",
                    timed.1
                );
                let between: Vec<u64> = marks.windows(2).map(|w| w[1] - w[0]).collect();
                let turns = &between[2..between.len() - 1];
                assert!(
                    between[0] == 200_008 && turns.iter().all(|n| *n == 60_000),
                    "seed {seed} {inputs:?} optimised: {optimise} {between:?}\n{}",
                    timed.1
                );
            }
        }
    }
}

macro_rules! seeds {
    ($($name:ident: $first:literal;)*) => {
        $(#[test]
        fn $name() {
            random_programs($first);
        })*
    };
}

seeds! {
    random_0: 1;
    random_1: 1001;
    random_2: 2001;
    random_3: 3001;
}

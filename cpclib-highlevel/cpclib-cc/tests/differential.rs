//! Random expressions, compared with what Rust computes

mod common;
use common::values;

/// A small generator: the tests must always be the same
struct Random(u64);

impl Random {
    fn next(&mut self, below: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % below as u64) as u32
    }

    fn word(&mut self) -> u16 {
        // the limits are more interesting than the others
        match self.next(4) {
            0 => [0, 1, 2, 127, 128, 255, 256, 32767, 32768, 65535][self.next(10) as usize],
            1 => self.next(256) as u16,
            _ => self.next(65536) as u16
        }
    }
}

/// A value of type `int` or `unsigned int`
#[derive(Clone, Copy, Debug)]
struct Int {
    bits: u16,
    signed: bool
}

impl Int {
    fn value(self) -> i32 {
        if self.signed {
            self.bits as i16 as i32
        }
        else {
            self.bits as i32
        }
    }
}

const TYPES: [&str; 4] = ["u8", "i8", "u16", "i16"];

fn convert(bits: u16, ty: usize) -> Int {
    match ty {
        0 => {
            Int {
                bits: bits & 0xFF,
                signed: true
            }
        },
        1 => {
            Int {
                bits: bits as u8 as i8 as i16 as u16,
                signed: true
            }
        },
        ty => {
            Int {
                bits,
                signed: ty == 3
            }
        },
    }
}

struct Program {
    random: Random,
    variables: Vec<(String, usize, u16)>
}

impl Program {
    fn expression(&mut self, depth: u32) -> (String, Int) {
        if depth == 0 || self.random.next(8) == 0 {
            if self.random.next(4) == 0 {
                let value = self.random.word() & 0x7FFF;
                return (
                    value.to_string(),
                    Int {
                        bits: value,
                        signed: true
                    }
                );
            }
            let i = self.random.next(self.variables.len() as u32) as usize;
            let (name, ty, bits) = &self.variables[i];
            return (name.clone(), convert(*bits, *ty));
        }
        let int = |v: bool| {
            Int {
                bits: v as u16,
                signed: true
            }
        };
        match self.random.next(20) {
            0 => {
                let (a, x) = self.expression(depth - 1);
                (
                    format!("(-{a})"),
                    Int {
                        bits: x.bits.wrapping_neg(),
                        ..x
                    }
                )
            },
            1 => {
                let (a, x) = self.expression(depth - 1);
                (format!("(~{a})"), Int { bits: !x.bits, ..x })
            },
            2 => {
                let (a, x) = self.expression(depth - 1);
                (format!("(!{a})"), int(x.bits == 0))
            },
            3 | 4 => {
                let (a, x) = self.expression(depth - 1);
                let ty = self.random.next(4) as usize;
                (format!("(({}){a})", TYPES[ty]), convert(x.bits, ty))
            },
            5 => {
                let (c, z) = self.expression(depth - 1);
                let (a, x) = self.expression(depth - 1);
                let (b, y) = self.expression(depth - 1);
                let bits = if z.bits != 0 { x.bits } else { y.bits };
                (
                    format!("({c} ? {a} : {b})"),
                    Int {
                        bits,
                        signed: x.signed && y.signed
                    }
                )
            },
            6 | 7 => {
                let (a, x) = self.expression(depth - 1);
                let left = self.random.next(2) == 0;
                let count = self.random.next(16);
                let text = if self.random.next(2) == 0 {
                    count.to_string()
                }
                else {
                    format!("shift{count}")
                };
                let bits = if left {
                    x.bits << count
                }
                else {
                    (x.value() >> count) as u16
                };
                (
                    format!("({a} {} {text})", if left { "<<" } else { ">>" }),
                    Int { bits, ..x }
                )
            },
            n => {
                let (a, x) = self.expression(depth - 1);
                let (b, y) = self.expression(depth - 1);
                let signed = x.signed && y.signed;
                let (v, w) = (Int { signed, ..x }.value(), Int { signed, ..y }.value());
                let (op, result) = match n {
                    8 => ("+", v.wrapping_add(w)),
                    9 => ("-", v.wrapping_sub(w)),
                    10 => ("*", v.wrapping_mul(w)),
                    11 => ("&", v & w),
                    12 => ("|", v | w),
                    13 => ("^", v ^ w),
                    14 | 15 => {
                        // never by 0
                        let w = Int {
                            bits: y.bits | 1,
                            signed
                        }
                        .value();
                        let (op, result) = if n == 14 {
                            ("/", v.wrapping_div(w))
                        }
                        else {
                            ("%", v.wrapping_rem(w))
                        };
                        return (
                            format!("({a} {op} ({b} | 1))"),
                            Int {
                                bits: result as u16,
                                signed
                            }
                        );
                    },
                    16 => {
                        let (op, result) = match self.random.next(2) {
                            0 => ("&&", v != 0 && w != 0),
                            _ => ("||", v != 0 || w != 0)
                        };
                        return (format!("({a} {op} {b})"), int(result));
                    },
                    _ => {
                        let (op, result) = match self.random.next(6) {
                            0 => ("==", v == w),
                            1 => ("!=", v != w),
                            2 => ("<", v < w),
                            3 => ("<=", v <= w),
                            4 => (">", v > w),
                            _ => (">=", v >= w)
                        };
                        return (format!("({a} {op} {b})"), int(result));
                    }
                };
                (
                    format!("({a} {op} {b})"),
                    Int {
                        bits: result as u16,
                        signed
                    }
                )
            }
        }
    }
}

fn check(seed: u64) {
    const EXPRESSIONS: usize = 60;
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let variables = (0..8)
        .map(|i| (format!("{}_{i}", TYPES[i % 4]), i % 4, random.word()))
        .collect();
    let mut program = Program { random, variables };

    let mut declarations = String::new();
    for (name, ty, bits) in &program.variables {
        declarations.push_str(&format!(
            "{} {name} = ({}){bits}u;\n",
            TYPES[*ty], TYPES[*ty]
        ));
    }
    for i in 0..16 {
        declarations.push_str(&format!("u8 shift{i} = {i};\n"));
    }
    declarations.push_str("u8 byte; i16 *where; i16 word;\n");
    let mut body = String::from("where = &word;\n");
    let mut expected = Vec::new();
    let mut texts = Vec::new();
    for i in 0..EXPRESSIONS {
        let (text, value) = program.expression(1 + i as u32 % 4);
        // as a word, as a byte, in memory, and as a condition
        body.push_str(&match i % 4 {
            0 => format!("out({text});\n"),
            1 => format!("byte = {text}; out(byte);\n"),
            2 => format!("*where = {text}; out(word);\n"),
            _ => format!("if ({text}) out(1); else out(0);\n")
        });
        expected.push(match i % 4 {
            1 => value.bits & 0xFF,
            3 => (value.bits != 0) as u16,
            _ => value.bits
        });
        texts.push(text);
    }
    let found = values(&declarations, &body);
    assert_eq!(found.len(), expected.len());
    for ((found, expected), text) in found.iter().zip(&expected).zip(&texts) {
        assert_eq!(found, expected, "seed {seed}: {text}\n{declarations}");
    }
}

/// Each test has its own programs, to use several processors
macro_rules! seeds {
    ($($name:ident: $from:literal;)*) => {
        $(#[test]
        fn $name() {
            let count: u64 = std::env::var("CPCC_SEEDS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2);
            for seed in 0..count {
                check($from + seed);
            }
        })*
    };
}

seeds! {
    random_0: 1000;
    random_1: 2000;
    random_2: 3000;
    random_3: 4000;
}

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

    fn pick(&mut self, values: &[u32]) -> u32 {
        values[self.next(values.len() as u32) as usize]
    }

    fn word(&mut self) -> u32 {
        // the limits are more interesting than the others
        match self.next(4) {
            0 => self.pick(&[0, 1, 2, 127, 128, 255, 256, 32767, 32768, 65535]),
            1 => self.next(256),
            _ => self.next(65536)
        }
    }

    fn long(&mut self) -> u32 {
        match self.next(4) {
            0 => {
                self.pick(&[
                    0,
                    1,
                    65535,
                    65536,
                    0x00FF_FFFF,
                    0x7FFF_FFFF,
                    0x8000_0000,
                    0xFFFF_FFFF
                ])
            },
            1 => self.word(),
            _ => self.next(65536) << 16 | self.next(65536)
        }
    }
}

/// The types of an expression once promoted: `int`, `unsigned`, `long`, `unsigned long`
#[derive(Clone, Copy, Debug, PartialEq)]
struct Type {
    long: bool,
    signed: bool
}

const INT: Type = Type {
    long: false,
    signed: true
};

impl Type {
    fn value(self, value: i64) -> Int {
        let value = match (self.long, self.signed) {
            (false, true) => value as i16 as i64,
            (false, false) => value as u16 as i64,
            (true, true) => value as i32 as i64,
            (true, false) => value as u32 as i64
        };
        Int { value, ty: self }
    }

    /// The type of an operation on both
    fn with(self, other: Type) -> Type {
        let long = self.long || other.long;
        // a long holds all the values of an unsigned int
        let signed = |ty: Type| ty.signed || (long && !ty.long);
        Type {
            long,
            signed: signed(self) && signed(other)
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Int {
    value: i64,
    ty: Type
}

const TYPES: [&str; 6] = ["u8", "i8", "u16", "i16", "u32", "i32"];

fn convert(value: i64, ty: usize) -> Int {
    match ty {
        0 => INT.value(value as u8 as i64),
        1 => INT.value(value as i8 as i64),
        ty => {
            Type {
                long: ty >= 4,
                signed: ty % 2 == 1
            }
            .value(value)
        },
    }
}

struct Program {
    random: Random,
    /// Without `long`, there are more expressions of 8 and 16 bits
    nb_types: u32,
    variables: Vec<(String, usize, u32)>
}

impl Program {
    fn expression(&mut self, depth: u32) -> (String, Int) {
        if depth == 0 || self.random.next(8) == 0 {
            if self.random.next(4) == 0 {
                if self.nb_types > 4 && self.random.next(2) == 0 {
                    let value = self.random.long() & 0x7FFF_FFFF;
                    let ty = Type {
                        long: true,
                        signed: true
                    };
                    return (format!("{value}l"), ty.value(value as i64));
                }
                let value = self.random.word() & 0x7FFF;
                return (value.to_string(), INT.value(value as i64));
            }
            let i = self.random.next(self.variables.len() as u32) as usize;
            let (name, ty, bits) = &self.variables[i];
            return (name.clone(), convert(*bits as i64, *ty));
        }
        let int = |v: bool| INT.value(v as i64);
        match self.random.next(20) {
            0 => {
                let (a, x) = self.expression(depth - 1);
                (format!("(-{a})"), x.ty.value(-x.value))
            },
            1 => {
                let (a, x) = self.expression(depth - 1);
                (format!("(~{a})"), x.ty.value(!x.value))
            },
            2 => {
                let (a, x) = self.expression(depth - 1);
                (format!("(!{a})"), int(x.value == 0))
            },
            3 | 4 => {
                let (a, x) = self.expression(depth - 1);
                let ty = self.random.next(self.nb_types) as usize;
                (format!("(({}){a})", TYPES[ty]), convert(x.value, ty))
            },
            5 => {
                let (c, z) = self.expression(depth - 1);
                let (a, x) = self.expression(depth - 1);
                let (b, y) = self.expression(depth - 1);
                let value = if z.value != 0 { x.value } else { y.value };
                (format!("({c} ? {a} : {b})"), x.ty.with(y.ty).value(value))
            },
            6 | 7 => {
                let (a, x) = self.expression(depth - 1);
                let left = self.random.next(2) == 0;
                let count = self.random.next(if x.ty.long { 32 } else { 16 });
                let text = if self.random.next(2) == 0 {
                    count.to_string()
                }
                else {
                    format!("shift{count}")
                };
                let value = if left {
                    x.value << count
                }
                else {
                    x.value >> count
                };
                (
                    format!("({a} {} {text})", if left { "<<" } else { ">>" }),
                    x.ty.value(value)
                )
            },
            n => {
                let (a, x) = self.expression(depth - 1);
                let (b, y) = self.expression(depth - 1);
                let ty = x.ty.with(y.ty);
                let (v, w) = (ty.value(x.value).value, ty.value(y.value).value);
                let (op, result) = match n {
                    8 => ("+", v + w),
                    9 => ("-", v - w),
                    10 => ("*", v.wrapping_mul(w)),
                    11 => ("&", v & w),
                    12 => ("|", v | w),
                    13 => ("^", v ^ w),
                    14 | 15 => {
                        // never by 0
                        let w = w | 1;
                        let (op, result) = if n == 14 { ("/", v / w) } else { ("%", v % w) };
                        return (format!("({a} {op} ({b} | 1))"), ty.value(result));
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
                (format!("({a} {op} {b})"), ty.value(result))
            }
        }
    }
}

fn check(seed: u64, nb_types: u32) {
    const EXPRESSIONS: usize = 60;
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let variables = (0..nb_types as usize * 2)
        .map(|i| {
            let ty = i % nb_types as usize;
            let value = if ty >= 4 {
                random.long()
            }
            else {
                random.word()
            };
            (format!("{}_{i}", TYPES[ty]), ty, value)
        })
        .collect();
    let mut program = Program {
        random,
        nb_types,
        variables
    };

    let mut declarations = String::new();
    for (name, ty, bits) in &program.variables {
        declarations.push_str(&format!(
            "{} {name} = ({}){bits}ul;\n",
            TYPES[*ty], TYPES[*ty]
        ));
    }
    for i in 0..32 {
        declarations.push_str(&format!("u8 shift{i} = {i};\n"));
    }
    declarations.push_str(
        "u8 byte; i16 *where; i16 word; u32 *there; u32 big;
         void both(u32 v) { out(v); out(v >> 16); }\n"
    );
    let mut body = String::from("where = &word; there = &big;\n");
    let mut expected = Vec::new();
    for i in 0..EXPRESSIONS {
        let (text, x) = program.expression(1 + i as u32 % 4);
        let low = x.value as u16;
        // as a word, as a byte, in memory, as a condition, and with 32 bits
        let (line, results) = match i % if nb_types > 4 { 6 } else { 4 } {
            0 => (format!("out({text});"), vec![low]),
            1 => (format!("byte = {text}; out(byte);"), vec![low & 0xFF]),
            2 => (format!("*where = {text}; out(word);"), vec![low]),
            3 => {
                (
                    format!("if ({text}) out(1); else out(0);"),
                    vec![(x.value != 0) as u16]
                )
            },
            4 => (format!("both({text});"), vec![low, (x.value >> 16) as u16]),
            _ => {
                (
                    format!("*there = {text}; out(big); out(big >> 16);"),
                    vec![low, (x.value >> 16) as u16]
                )
            },
        };
        body.push_str(&line);
        body.push('\n');
        expected.extend(results.into_iter().map(|v| (v, line.clone())));
    }
    let found = values(&declarations, &body);
    assert_eq!(found.len(), expected.len());
    for (found, (expected, line)) in found.iter().zip(&expected) {
        assert_eq!(found, expected, "seed {seed}: {line}\n{declarations}");
    }
}

/// Each test has its own programs, to use several processors
macro_rules! seeds {
    ($($name:ident: $from:literal, $nb_types:literal;)*) => {
        $(#[test]
        fn $name() {
            let count: u64 = std::env::var("CPCC_SEEDS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2);
            for seed in 0..count {
                check($from + seed, $nb_types);
            }
        })*
    };
}

seeds! {
    random_0: 1000, 4;
    random_1: 2000, 4;
    random_2: 3000, 4;
    random_3: 4000, 4;
    long_0: 5000, 6;
    long_1: 6000, 6;
    long_2: 7000, 6;
    long_3: 8000, 6;
}

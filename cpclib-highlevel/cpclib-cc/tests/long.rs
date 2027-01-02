//! Integers of 32 bits.
//! Their operators are verified with random expressions in `differential.rs`.

mod common;
use common::{PRELUDE, compile, error, execute_with, run_files, values, warnings, with_stack};

const BOTH: &str = "void both(u32 v) { out(v >> 16); out(v); }\n";

fn split(values: &[u32]) -> Vec<u16> {
    values
        .iter()
        .flat_map(|v| [(v >> 16) as u16, *v as u16])
        .collect()
}

#[track_caller]
fn longs(declarations: &str, body: &str, expected: &[u32]) {
    assert_eq!(
        values(&format!("{declarations}\n{BOTH}"), body),
        split(expected)
    );
}

fn assembly(source: &str) -> String {
    let source = format!("{PRELUDE}{source}");
    with_stack(move || {
        compile(&[("test.c", &source)], true, true)
            .unwrap_or_else(|e| panic!("{e}"))
            .1
    })
}

#[test]
fn types_and_literals() {
    longs(
        "#include <stdint.h>\nlong int a = -1; unsigned long int b = 0xFFFFFFFF; signed long c = 5L; int32_t d = -2; uint32_t e = 3UL;",
        "both(sizeof(long)); both(sizeof a); both(a); both(b); both(c); both(d); both(e);
         both(sizeof 32767); both(sizeof 32768); both(sizeof 0x8000); both(sizeof 0x10000); both(sizeof 1l);
         both(1000 * 1000l); both(a < 0); both(b < 0);",
        &[
            4,
            4,
            0xFFFF_FFFF,
            0xFFFF_FFFF,
            5,
            0xFFFF_FFFE,
            3,
            2,
            4,
            2,
            4,
            4,
            1_000_000,
            1,
            0
        ]
    );
    for (bad, expected) in [
        ("long long x;", "long long"),
        ("unsigned long x = 4294967296;", "4294967295"),
        ("long char x;", "long")
    ] {
        let message = error(&format!("{bad} void main(void) {{}}"));
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn conversions() {
    longs(
        "volatile i8 c = -5; volatile u8 uc = 250; volatile i16 i = -300; volatile u16 u = 65000; volatile i32 l = 0x12345678;",
        "both(c); both(uc); both(i); both(u); both((u8)l); both((i8)l); both((u16)l); both((i16)(l << 1));
         both((_Bool)(l & 0x10000000)); both(c + 100000); both(u + 1l); both(i * 1000l); both((long)u * u);
         both(u + u); both((u32)i); both(i < u); both(i < 100000); both(u > l);",
        &[
            -5i32 as u32,
            250,
            -300i32 as u32,
            65000,
            0x78,
            0x78,
            0x5678,
            0xFFFF_ACF0,
            1,
            99_995,
            65001,
            -300_000i32 as u32,
            4_225_000_000,
            64464,
            -300i32 as u32,
            0,
            1,
            0
        ]
    );
}

#[test]
fn in_structures_arrays_and_pointers() {
    longs(
        "struct player { u8 lives; u32 score; i32 moves[3]; } players[2] = {{3, 123456, {-1, 2, 70000}}, {1, 99999, {5}}};
         const i32 steps[] = {100000, -100000, 7};
         struct player *volatile current = players;
         u32 *next(u32 *p) { return p + 1; }",
        "both(sizeof(struct player)); both(current->score); both(current[1].score);
         current->score += 1000; both(players[0].score); both(current->moves[2]--); both(players[0].moves[2]);
         i32 total = 0; for (u8 i = 0; i < 3; i++) total += steps[i] * (i + 1); both(total);
         u32 table[3]; u32 *p = table; *p++ = 1; *p++ = 65536; *p = ~0ul; both(table[1]); both(*next(table + 1)); both(p - table);
         struct player copy = *current; both(copy.score); both(++copy.score); both(copy.score++); both(copy.score);
         current->moves[1] <<= 20; both(current->moves[1]); current->moves[1] /= -3; both(current->moves[1]);",
        &[
            17,
            123_456,
            99_999,
            124_456,
            70_000,
            69_999,
            (100_000 - 200_000 + 21i32) as u32,
            65536,
            0xFFFF_FFFF,
            2,
            124_456,
            124_457,
            124_457,
            124_458,
            2 << 20,
            -699_050i32 as u32
        ]
    );
}

#[test]
fn arguments_and_results() {
    longs(
        "u32 first(u32 a, u16 b) { return a - b; }
         u32 second(u32 a, u32 b) { return b < 9 ? a - b : second(a - 1, b - 1); }
         i32 mixed(u8 a, i32 b, u16 c, i32 d, i8 e) { return a + b * c - d + e; }
         u32 (*volatile p_first)(u32, u16) = first;
         
         u32 factorial(u8 n) { return n < 2 ? 1 : n * factorial(n - 1); }
         u32 fibonacci(u32 n) { return n < 2 ? n : fibonacci(n - 1) + fibonacci(n - 2); }",
        "both(p_first(100000, 1)); both(mixed(200, -70000, 30000, 123456789, -3)); both(second(second(100000, 6), second(7, 2))); both(second(100, 20));
         both(factorial(12)); both(fibonacci(12));",
        &[
            99_999,
            (200i64 - 70_000 * 30_000 - 123_456_789 - 3) as u32,
            99_989,
            80,
            479_001_600,
            144
        ]
    );
}

#[test]
fn with_assembly() {
    let run = run_files(&[
        (
            "main.c",
            &format!(
                "{PRELUDE}{BOTH}
extern u32 swap(u32 value __reg(dehl)) __returns(dehl) __clobbers();
extern u32 twice(u32 value);
u32 counter = 0x1FFFF;
extern void count(void);
#include_asm \"routines.asm\"
void main(void) {{ both(swap(0x12345678)); both(twice(100000)); count(); both(counter); }}"
            )
        ),
        (
            "routines.asm",
            "swap: ex de,hl : ret
twice: add hl,hl : ex de,hl : adc hl,hl : ex de,hl : ret
count: ld hl,(counter) : inc hl : ld (counter),hl : ld a,h : or l : ret nz
 ld hl,(counter+2) : inc hl : ld (counter+2),hl : ret\n"
        )
    ]);
    assert_eq!(run.values, split(&[0x5678_1234, 200_000, 0x20000]));
}

#[test]
fn switches() {
    assert_eq!(
        values(
            "u8 which(u32 v) {
                switch (v) { case 0: return 1; case 65536: return 2; case 100000: case 100001: return 3; case 4294967295: return 4; case 5: return 5; }
                return 0;
             }
             u8 (*volatile p)(u32) = which;
             u8 sign(i32 v) { switch (v) { case -1: return 1; case -100000: return 2; default: return 3; } }
             u8 (*volatile q)(i32) = sign;",
            "out(p(0)); out(p(65536)); out(p(1)); out(p(100001)); out(p(~0ul)); out(p(5)); out(p(65541));
             out(q(-1)); out(q(-100000)); out(q(65535));"
        ),
        [1, 2, 0, 3, 4, 5, 0, 1, 2, 3]
    );
}

#[test]
fn computed_while_compiling() {
    longs(
        "u32 squares[20];
         __compile_time void fill(void) { for (u16 i = 0; i < 20; i++) squares[i] = (u32)i * i * 1000; }
         u32 power(u8 n) { u32 r = 1; while (n--) r *= 3; return r; }
         enum { SECONDS = 86400 / 2 };
         i32 pi = 355l * 10000 / 113;",
        "both(squares[19]); both(power(20)); both(SECONDS); both(pi);",
        &[361_000, 3_486_784_401, 43200, 31415]
    );
    let asm = assembly(
        "u32 power(u8 n) { u32 r = 1; while (n--) r *= 3; return r; }
         void main(void) { u32 v = power(20); out(v >> 16); out(v); }"
    );
    assert!(!asm.contains("__rt_mul"), "{asm}");
}

/// What only needs 16 bits is computed with 16 bits
#[test]
fn narrowed() {
    let source = "volatile u16 a = 300, b = 200; volatile u32 l = 0x12345678;
         void main(void) { out((u16)((u32)a + b)); out((u16)(l >> 16)); out((u8)(l >> 8)); out(a < 100000); }";
    assert_eq!(
        values("", "").len()
            + run_files(&[("t.c", &format!("{PRELUDE}{source}"))])
                .values
                .len(),
        4
    );
    assert_eq!(
        run_files(&[("t.c", &format!("{PRELUDE}{source}"))]).values,
        [500, 0x1234, 0x56, 1]
    );
    let asm = assembly(source);
    for costly in ["__rt_", "adc", "sbc"] {
        assert!(!asm.contains(costly), "{asm}");
    }
}

/// The divisions of 32 bits use IX: an interrupt that does one has to keep it
#[test]
fn in_interrupts() {
    let source = format!(
        "{PRELUDE}{BOTH}
volatile u32 ticks = 1000000;
__interrupt void handler(void) {{ ticks = ticks * 3 / 2; if (ticks > 100000000) ticks = 1000000; }}
void main(void) {{
    __bare_metal {{
        __asm
            ld a,#c3 : ld (#38),a
            ld hl,handler : ld (#39),hl
            im 1 : ei
        __endasm;
        u32 x = 4000000000;
        u32 sum = 0;
        for (u8 i = 1; i < 60; i++) sum += x / i % 1000 * i;
        __asm
            di
        __endasm;
        both(sum);
        out(ticks != 1000000);
    }}
}}"
    );
    let mut expected = split(&[(1..60u32).map(|i| 4_000_000_000 / i % 1000 * i).sum()]);
    expected.push(1);
    for optimise in [false, true] {
        let source = source.clone();
        let code = with_stack(move || {
            compile(&[("test.c", &source)], optimise, true)
                .unwrap_or_else(|e| panic!("{e}"))
                .0
        });
        assert_eq!(execute_with(&code, Some(701)).values, expected);
    }
}

/// The end of an address that a `long` partly covers does not stay
#[test]
fn initialisers_given_twice() {
    longs(
        "u8 k;
         struct cell { u8 first; union { u32 number; struct { u8 a[3]; u8 *p; } parts; } u; };
         struct cell c = {.u.parts.p = &k, .u.number = 0x01020304, .first = 9};
         u32 t[3] = {[1] = 70000, [0] = 5, [1] = 80000};",
        "both(c.u.number); both(c.first); both((u16)c.u.parts.p); both(t[0]); both(t[1]); both(t[2]);",
        &[0x0102_0304, 9, 1, 5, 80000, 0]
    );
}

#[test]
fn constants_that_are_too_big_are_reported() {
    for (bad, expected) in [
        (
            "u16 w = 70000;",
            "70000 does not fit in `unsigned int`: 4464 is kept"
        ),
        (
            "u8 b = 70000;",
            "70000 does not fit in `unsigned char`: 112 is kept"
        ),
        (
            "u16 w; u8 f(void) { return w < 70000; }",
            "this is always true"
        ),
        (
            "i16 w; u8 f(void) { return w == 40000; }",
            "this is always false"
        )
    ] {
        let said = warnings(&format!("{bad} void main(void) {{ }}"));
        assert!(said.contains(expected), "{said}");
    }
    for good in [
        "u16 w = 40000; i16 s = 0x8000; u32 l = -1; u16 m = -1; u16 n = ~0x80;",
        "u16 w; u8 f(void) { return w < 40000; }",
        "u32 l; u8 f(void) { return l > 70000; }"
    ] {
        assert_eq!(warnings(&format!("{good} void main(void) {{ }}")), "");
    }
}

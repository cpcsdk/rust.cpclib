//! What makes the code faster: registers, inlining, and the promises they rely on.

mod common;

use common::{compile, execute, run, with_stack};

const OUT: &str = "typedef unsigned char u8;
extern void out(unsigned v __reg(hl)) __at(0xBE00);\n";

/// The code of a function, without the comments
fn function<'a>(asm: &'a str, name: &str) -> Vec<&'a str> {
    asm.lines()
        .skip_while(|l| *l != format!("{name}:"))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter(|l| !l.trim_start().starts_with(';'))
        .map(str::trim)
        .collect()
}

fn assembly(source: &str) -> String {
    let source = format!("{OUT}{source}");
    with_stack(move || {
        compile(&[("test.c", &source)], true, true)
            .unwrap_or_else(|e| panic!("{e}"))
            .1
    })
}

#[test]
fn the_variables_of_a_loop_are_in_registers() {
    let source = "
unsigned sum(const u8 *p, u8 n) { unsigned t = 0; while (n--) t += *p++; return t; }
unsigned (*volatile by_address)(const u8 *, u8) = sum;
const u8 values[5] = {1, 2, 3, 200, 100};
void main(void) { out(by_address(values, 5)); }";
    assert_eq!(run(&format!("{OUT}{source}")).values, [306]);
    let asm = assembly(source);
    let code = function(&asm, "sum");
    let in_memory = code.iter().filter(|l| l.contains("(sum.")).count();
    // only one of the three has no room
    assert!(in_memory <= 3, "{code:#?}");
}

#[test]
fn small_functions_are_inlined() {
    let source = "
static u8 twice(u8 x) { return x << 1; }
static u8 min(u8 a, u8 b) { if (a < b) return a; return b; }
// its loop or condition cannot be moved out of a condition
static u8 low(u8 a, u8 b) { if (a < b) return a; return b; }
static unsigned weigh(unsigned a, unsigned b) { a = a * 3; return a + b; }
inline void twins(unsigned a) { for (u8 i = 0; i < 2; i++) { if (a == 7) continue; out(a + i); } }
volatile u8 three = 3;
void main(void) {
    u8 n = three;
    out(twice(twice(n)));
    out(min(min(n, 9), min(2, n)));
    out(weigh(n, weigh(n + 1, weigh(1, n))));
    u8 once = n++ + min(n, 100) * 0;
    out(once);
    if (n > 200 && low(n, 3) == 3) out(0);
    out(n > 3 ? low(n, 50) : weigh(n, n));
    twins(5); twins(7);
    while (min(n, 6) < 6) n++;
    out(n);
}";
    // a = 1, b = 3: 6; a = 4: 18; a = 3: 27
    assert_eq!(
        run(&format!("{OUT}{source}")).values,
        [12, 2, 27, 3, 4, 5, 6, 6]
    );
    let asm = assembly(source);
    for gone in ["twice:", "min:", "weigh:", "twins:"] {
        assert!(!asm.contains(gone), "{gone} is in:\n{asm}");
    }
}

#[test]
fn volatile_accesses_are_all_done() {
    let source = "
extern volatile u8 port __at(0xBE40);
struct chip { u8 status; volatile u8 data; };
#define CHIP ((volatile struct chip *)0xBE50)
void main(void) {
    volatile u8 wait;
    u8 normal = 1;
    *(volatile u8 *)0xBE30;
    port; port;
    (void)CHIP->status;
    CHIP->data, normal++;
    for (wait = 0; wait < 3; wait++);
    out(wait + normal);
}";
    assert_eq!(run(&format!("{OUT}{source}")).values, [5]);
    let asm = assembly(source);
    let code = function(&asm, "main");
    let count = |text: &str| code.iter().filter(|l| l.contains(text)).count();
    let (port, other) = (0xBE40, 0xBE30);
    assert_eq!(count(&format!("({port})")), 2, "{code:#?}");
    assert_eq!(count(&format!("({other})")), 1, "{code:#?}");
    assert_eq!(count(&format!("({})", 0xBE50)), 1, "{code:#?}");
    assert_eq!(count(&format!("({})", 0xBE51)), 1, "{code:#?}");
    assert!(count("main.wait") >= 4, "{code:#?}");
}

#[test]
fn the_types_of_volatile_things() {
    let source = "
typedef volatile unsigned reg;
reg registers[3] = {1, 2, 3};
volatile struct { u8 a; struct { u8 b[2]; } in; } s = {4, {{5, 6}}};
u8 *volatile pointer;
u8 plain = 9;
unsigned total(reg *from, u8 n) { unsigned t = 0; while (n--) t += *from++; return t; }
void main(void) {
    volatile u8 *to = &s.in.b[1];
    *to += 1;
    pointer = &plain;
    registers[1]++;
    out(total(registers, 3)); out(s.a + s.in.b[0] + s.in.b[1]);
    out(*pointer); out(sizeof registers + sizeof s);
}";
    assert_eq!(run(&format!("{OUT}{source}")).values, [7, 16, 9, 9]);
}

/// A register is only kept during a call when its declaration says it can be
#[test]
fn the_registers_that_assembly_modifies_are_known() {
    let asm_file = "
careful: ; only a and the flags
    add a,7
    ret
careless:
    ld bc,#dead
    ld de,#beef
    ld hl,#1234
    xor a
    ret
";
    let source = format!(
        "{OUT}
#include_asm \"test.asm\"
extern u8 careful(u8 x __reg(a)) __clobbers(af);
extern void careless(void);
volatile u8 five = 5;
void main(void) {{
    u8 a = five, b = a + 1;
    unsigned c = a * 1000, d = c + 3;
    for (u8 i = 0; i < 3; i++) {{ b += careful(i); c += b; }}
    out(a); out(b); out(c); out(d);
    for (u8 i = 0; i < 3; i++) {{ careless(); a += i; d -= b; }}
    out(a); out(b); out(c); out(d);
}}"
    );
    for optimise in [false, true] {
        let source = source.clone();
        let (code, asm) = with_stack(move || {
            compile(
                &[("test.c", &source), ("test.asm", asm_file)],
                optimise,
                optimise
            )
            .unwrap_or_else(|e| panic!("{e}"))
        });
        assert_eq!(
            execute(&code).values,
            [5, 30, 5055 + 9, 5003, 8, 30, 5064, 5003 - 90],
            "{asm}"
        );
    }
}

#[test]
fn assembly_can_name_a_local_variable() {
    let source = "
static void step(u8 by) {
    u8 x = by + 1;
    __asm
        ld a,(test__step.x)
        add a,a
        ld (test__step.x),a
    __endasm;
    out(x);
}
void main(void) { step(3); step(4); }";
    assert_eq!(run(&format!("{OUT}{source}")).values, [8, 10]);
}

#[test]
fn a_sign_that_cannot_be_is_forgotten() {
    let source = "
struct box { u8 x, y; } boxes[3] = {{10, 250}, {13, 255}, {250, 3}};
u8 near(const struct box *a, const struct box *b) { return a->x < b->x + 4 && b->y < a->y + 6; }
u8 high(unsigned a) { return a < 0xC000; }
u8 (*volatile by_address)(const struct box *, const struct box *) = near;
u8 (*volatile in_memory)(unsigned) = high;
void main(void) {
    for (u8 i = 0; i < 3; i++) for (u8 j = 0; j < 3; j++) out(by_address(boxes + i, boxes + j));
    out(in_memory(0xBFFF)); out(in_memory(0xC000));
}";
    assert_eq!(
        run(&format!("{OUT}{source}")).values,
        [1, 1, 1, 1, 1, 1, 0, 0, 1, 1, 0]
    );
    let asm = assembly(source);
    let code = function(&asm, "near");
    assert!(!code.contains(&"xor 128"), "{code:#?}");
    assert!(function(&asm, "high").contains(&"cp 192"), "{asm}");
}

#[test]
fn no_division_routine_for_bytes() {
    let asm = assembly(
        "
u8 a, b; unsigned w;
void next(void) { a = (a + 1) % 64; b = (a * 3 + b) / 4; w = (a + b + 1) >> 1; }
void main(void) { next(); next(); }"
    );
    assert!(!asm.contains("__rt_"), "{asm}");
}

#[test]
fn the_sequences_of_a_loop() {
    let source = "
u8 all(const u8 *p, u8 n) { u8 s = 0; do s ^= *p++; while (--n); return s; }
void fill(u8 *p, unsigned n, u8 v) { while (n--) *p++ = v; }
u8 (*volatile by_address)(const u8 *, u8) = all;
void (*volatile pfill)(u8 *, unsigned, u8) = fill;
u8 t[300];
void main(void) { pfill(t, 299, 5); t[7] = 9; out(t[298]); out(t[299]); out(by_address(t, 9)); out(by_address(t, 10)); }";
    assert_eq!(run(&format!("{OUT}{source}")).values, [5, 0, 9, 12]);
    let asm = assembly(source);
    let code = function(&asm, "all");
    assert!(code.len() <= 11, "{code:#?}");
    let code = function(&asm, "fill");
    assert!(!code.iter().any(|l| l.contains("inc hl")), "{code:#?}");
}

/// Each one is called once more when its counter cannot be replaced
#[test]
fn counters_go_down_when_nobody_sees_it() {
    let source = "
volatile u8 v;
void plain(void) { for (u8 i = 0; i < 5; i++) v++; }
void from_3(void) { for (u8 i = 3; i < 5; i++) v++; }
void skips(void) { for (u8 i = 0; i < 9; i++) { if (v & 1) { v++; continue; } v += 3; } }
void none(void) { for (u8 i = 5; i < 5; i++) v++; }
void again(void) { u8 i = 0; for (u8 j = 0; j < 3; j++) do { v++; i++; } while (i < 4); }
void stops(void) { u8 i; for (i = 0; i < 7; i++) if (v++ == 12) break; v = i; }
void twice(void) { u8 i; for (i = 0; i < 7; i++) v++; for (i = 2; i < 7; i++) v++; }
void nested(void) { for (u8 i = 0; i < 3; i++) for (u8 j = 0; j < 4; j++) v++; }
void big(void) { for (u8 i = 0; i < 255; i++) v++; }
void (*volatile tests[9])(void) = {plain, from_3, skips, none, again, stops, twice, nested, big};
void main(void) { for (u8 i = 0; i < 9; i++) { v = 10; tests[i](); out(v); } }";
    assert_eq!(
        run(&format!("{OUT}{source}")).values,
        [15, 12, 29, 10, 16, 2, 22, 22, 9]
    );
    let asm = assembly(source);
    for name in ["plain", "from_3", "twice", "nested", "big"] {
        let code = function(&asm, name);
        assert!(!code.iter().any(|l| l.starts_with("cp ")), "{code:#?}");
        // the test at the beginning is known
        assert!(
            !code
                .iter()
                .any(|l| l.starts_with("jr ") && !l.contains(',')),
            "{code:#?}"
        );
    }
}

#[test]
fn a_jump_that_is_too_far_for_djnz() {
    let source = format!(
        "volatile u8 v; void main(void) {{ u8 n = 3; do {{ {} }} while (--n); out(v); }}",
        "v += 1; ".repeat(40)
    );
    assert_eq!(run(&format!("{OUT}{source}")).values, [120]);
    assert!(assembly(&source).contains("    dec b\n    jp nz,"));
}

#[test]
fn the_members_of_a_structure_are_near() {
    let source = "
struct thing { u8 x, y, dx, dy, life; unsigned frame; } things[2] = {{1, 2, 3, 4, 5, 6}, {250, 190, 9, 8, 7, 6}};
void move(struct thing *t) {
    if (t->x > 100) t->dx = -t->dx;
    if (t->y > 100) t->dy = -t->dy;
    t->x += t->dx; t->frame++; t->life--;
}
void (*volatile by_address)(struct thing *) = move;
void main(void) {
    by_address(things); by_address(things + 1);
    for (u8 i = 0; i < 2; i++) { out(things[i].x); out(things[i].dx); out(things[i].dy); out(things[i].life); out(things[i].frame); }
}";
    assert_eq!(
        run(&format!("{OUT}{source}")).values,
        [4, 3, 4, 4, 7, 241, 247, 248, 6, 7]
    );
    let asm = assembly(source);
    let code = function(&asm, "user_move");
    assert!(code.len() < 48, "{code:#?}");
}

#[test]
fn words_are_shifted_by_7_through_8() {
    let source = "
unsigned left(unsigned x) { return x << 7; }
unsigned right(unsigned x) { return x >> 7; }
int signed_right(int x) { return x >> 7; }
unsigned (*volatile tests[3])(unsigned) = {left, right, (unsigned (*)(unsigned))signed_right};
unsigned t[5] = {0, 1, 0x1234, 0x89AB, 0xFFFF};
void main(void) { for (u8 i = 0; i < 3; i++) for (u8 j = 0; j < 5; j++) out(tests[i](t[j])); }";
    let t = [0u16, 1, 0x1234, 0x89AB, 0xFFFF];
    let mut expected: Vec<u16> = t.iter().map(|x| x << 7).collect();
    expected.extend(t.iter().map(|x| x >> 7));
    expected.extend(t.iter().map(|x| (*x as i16 >> 7) as u16));
    assert_eq!(run(&format!("{OUT}{source}")).values, expected);
    assert!(function(&assembly(source), "left").len() < 7);
}

#[test]
fn a_whole_unpacker_is_in_registers() {
    let source = "
void unpack(u8 *d, const u8 *s) {
    for (;;) {
        u8 n = *s++;
        if (!n) return;
        if (n & 0x80) { u8 v = *s++; n &= 0x7F; do *d++ = v; while (--n); }
        else do *d++ = *s++; while (--n);
    }
}
const u8 packed[] = {0x85, 7, 3, 1, 2, 3, 0x82, 9, 0};
u8 t[12];
void (*volatile by_address)(u8 *, const u8 *) = unpack;
void main(void) { by_address(t, packed); for (u8 i = 0; i < 12; i++) out(t[i]); }";
    assert_eq!(
        run(&format!("{OUT}{source}")).values,
        [7, 7, 7, 7, 7, 1, 2, 3, 9, 9, 0, 0]
    );
    let asm = assembly(source);
    let code = function(&asm, "unpack");
    assert!(
        !code
            .iter()
            .any(|l| l.contains("unpack.") && l.contains('(')),
        "{code:#?}"
    );
    assert!(code.contains(&"ret z"), "{code:#?}");
}

#[test]
fn the_next_line_of_the_screen() {
    let source = "
u8 *next_line(u8 *p) { p += 0x800; if ((unsigned)p < 0xC000) p += 0xC050; return p; }
unsigned around(unsigned x) { return (x + 256) ^ (x - 512) ^ (x + 768); }
u8 *(*volatile by_address)(u8 *) = next_line;
unsigned (*volatile other)(unsigned) = around;
void main(void) {
    out((unsigned)by_address((u8 *)0xC123)); out((unsigned)by_address((u8 *)0xF905));
    out(other(0x12F3)); out(other(0xFF01));
}";
    let around = |x: u16| x.wrapping_add(256) ^ x.wrapping_sub(512) ^ x.wrapping_add(768);
    assert_eq!(
        run(&format!("{OUT}{source}")).values,
        [0xC923, 0xC155, around(0x12F3), around(0xFF01)]
    );
    let asm = assembly(source);
    let code = function(&asm, "next_line");
    assert!(code[..3] == ["ld a,h", "add a,8", "ld h,a"], "{code:#?}");
}

/// The source of a sprite is in a register while a line is copied
#[test]
fn a_variable_is_in_a_register_during_a_loop() {
    let source = "
u8 from[12] = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12}, to[0x900];
void copy(u8 *d, const u8 *s) {
    for (u8 h = 3; h; h--) {
        u8 *q = d;
        for (u8 w = 0; w < 4; w++) *q++ = *s++;
        d += 0x400; if (*s == 99) d += 0x123;
    }
}
u8 until(const u8 *p, u8 a, u8 b) {
    u8 n = 0;
    while (*p) { if (*p == a) return n; if (*p == b) break; p++; n++; }
    return n + *p;
}
void (*volatile by_address)(u8 *, const u8 *) = copy;
u8 (*volatile search)(const u8 *, u8, u8) = until;
void main(void) {
    by_address(to, from); out(to[3]); out(to[0x400]); out(to[0x403]); out(to[0x803]); out(to[4]);
    out(search(from, 5, 9)); out(search(from, 9, 5)); out(search(to, 9, 9));
}";
    assert_eq!(
        run(&format!("{OUT}{source}")).values,
        [4, 5, 8, 12, 0, 4, 9, 4]
    );
    let asm = assembly(source);
    let code = function(&asm, "copy");
    let end = code.iter().position(|l| l.starts_with("jr nz")).unwrap();
    let start = code[..end].iter().rposition(|l| l.ends_with(':')).unwrap();
    assert!(
        !code[start..end].iter().any(|l| l.contains("(copy.")),
        "{code:#?}"
    );
}

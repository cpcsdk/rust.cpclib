//! What the programs compute, with and without the peephole optimiser

mod common;
use common::{run, run_files, values};

#[test]
fn arithmetic_is_done_on_ints() {
    assert_eq!(
        values(
            "u8 a = 200; u8 b = 100; i8 c = -5; i16 d = -300; u16 e = 50000;",
            "out(a + b); out((u8)(a + b)); out(c); out(c * 3); out(d / 7); out(d % 7);
             out(e / 7); out(e % 7); out(a >> 3); out(d >> 2); out(e >> 2); out(c >> 1);
             out(-d); out(~a); out(a * b); out(e + e); out((i8)a); out(a / b); out(a % 7);"
        ),
        [
            300, 44, 65531, 65521, 65494, 65530, 7142, 6, 25, 65461, 12500, 65533, 300, 65335,
            20000, 34464, 65480, 2, 4
        ]
    );
}

#[test]
fn comparisons_respect_signs() {
    assert_eq!(
        values(
            "i8 neg = -1; u8 big = 255; i16 low = -32768; i16 high = 32767; u16 top = 65535;",
            "out(neg < 0); out(big > 0); out(neg == big); out(low < high); out(high > low);
             out(top > 1); out(neg < big); out(low <= low); out(high >= 32767); out(neg > -2);
             out(neg >= -128); out(big <= 255); out(top == neg); out(!big); out(!!big);
             out(neg > 127); out((u16)neg > 5u);"
        ),
        [1, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 0, 1]
    );
}

#[test]
fn logic_is_lazy() {
    assert_eq!(
        values(
            "u8 calls; u8 f(u8 x) { calls++; return x; }",
            "out(f(0) && f(1)); out(calls); out(f(1) || f(1)); out(calls);
             out(f(1) && f(2)); out(calls); out(f(0) || f(0)); out(calls);
             if (!(f(1) && !f(0))) out(99); else out(7);
             out(f(3) ? 10 : f(4)); out(calls);"
        ),
        [0, 1, 1, 2, 1, 4, 0, 6, 7, 10, 9]
    );
}

#[test]
fn loops_and_jumps() {
    assert_eq!(
        values(
            "",
            "u16 sum = 0;
             for (u8 i = 0; i < 10; i++) { if (i == 3) continue; if (i == 8) break; sum += i; }
             out(sum);
             u8 n = 5; while (n--) sum++; out(sum); out(n);
             do { sum -= 2; } while (sum > 10); out(sum);
             i8 k; for (k = 3; k >= 0; k--) sum += k; out(sum);
             goto end; sum = 0;
             end: out(sum);
             for (;;) { if (++sum == 20) break; } out(sum);
             while (1) { break; }
             for (u8 i = 0, j = 10; i < j; i++, j--) sum++; out(sum);"
        ),
        [25, 30, 255, 10, 16, 16, 20, 25]
    );
}

#[test]
fn switches() {
    assert_eq!(
        values(
            "u16 f(u8 x) { switch (x) { case 1: return 10; case 2: case 3: x = 50; break;
                case 200: x++; default: x += 2; } return x; }
             u16 g(i16 x) { switch (x) { case -1: return 1; case 1000: return 2; } return 3; }
             u16 h(i8 x) { switch (x) { case -5: return 1; case 251: return 2; default: return 3; } }",
            "out(f(1)); out(f(2)); out(f(3)); out(f(200)); out(f(9));
             out(g(-1)); out(g(1000)); out(g(0)); out(h(-5)); out(h(5));"
        ),
        [10, 50, 50, 203, 11, 1, 2, 3, 1, 3]
    );
}

#[test]
fn pointers_arrays_and_structs() {
    assert_eq!(
        values(
            "struct point { u8 x; i16 y; };
             struct box { struct point from, to; u8 name[3]; };
             struct box boxes[3] = {{{1, -2}, {3, 4}, \"ab\"}, {.to = {.y = 77}}, [2] = {{9}}};
             union both { u16 word; u8 bytes[2]; } both;
             u16 table[] = {100, 200, 300, 400};
             u8 grid[3][4] = {{1, 2, 3, 4}, {5, 6, 7, 8}};
             const u8 *names[] = {\"zero\", \"one\"};
             u16 *second = &table[1];
             void swap(u16 *a, u16 *b) { u16 t = *a; *a = *b; *b = t; }
             u8 length(const u8 *s) { const u8 *p = s; while (*p) p++; return p - s; }",
            "struct box *b = boxes; u8 i = 1; u16 *p = table;
             out(b->from.y); out(b[1].to.y); out((b + 2)->from.x); out(boxes[0].name[1]);
             out(sizeof(struct box)); out(sizeof table / sizeof *table);
             swap(&table[0], p + 3); out(table[0]); out(table[3]);
             out(grid[i][i + 1]); grid[i + 1][3] = 42; out(grid[2][3]); out(grid[2][2]);
             both.word = 0x1234; out(both.bytes[0]); out(both.bytes[1]);
             out(*second++); out(*second); out(*--second); out(second - table);
             out(length(names[1])); out(names[i][2]);
             i16 *y = &b[2].from.y; *y = 500; out(boxes[2].from.y); out((u8 *)&b[1] - (u8 *)b);
             i = 0; table[i++] = 7; out(table[0]); out(i); table[i] += 5; out(table[1]);
             out(&table[3] > &table[1]); out(p == 0); out(p != 0);"
        ),
        [
            65534, 77, 9, 98, 9, 4, 400, 100, 7, 42, 0, 0x34, 0x12, 200, 300, 200, 1, 3, 101, 500,
            9, 7, 1, 205, 1, 0, 1
        ]
    );
}

#[test]
fn local_initialisers_and_statics() {
    assert_eq!(
        values(
            "u16 next(void) { static u16 n = 40; return n++; }
             u16 sum(u8 k) { u8 t[] = {1, 2, k, [5] = 4}; u16 s = 0;
                for (u8 i = 0; i < sizeof t; i++) s += t[i]; t[0] = 99; return s; }",
            "out(next()); out(next()); out(next()); out(sum(10)); out(sum(20));
             u8 text[] = \"hey\"; out(sizeof text); out(text[2]);
             { u8 text = 3; out(text); } out(text[0]);"
        ),
        [40, 41, 42, 17, 27, 4, 121, 3, 104]
    );
}

#[test]
fn side_effects_happen_once() {
    assert_eq!(
        values(
            "u8 t[4] = {1, 2, 3, 4}; u8 n; u8 i(void) { return n++; } u16 w[3];",
            "t[i()] += 10; out(n); out(t[0]); t[i()]++; out(n); out(t[1]);
             u8 *p = t; *p++ = *(p + 1) + 1; out(p - t);
             u8 a, b; a = b = 5; out(a + b); a += b += 2; out(a); out(b);
             out((a = 3, a + 1)); w[1] = w[2] = 600; out(w[1]); out(w[2]);
             out(a++ + 10); out(a); out(a-- - 1); out(a); out(--a);"
        ),
        [1, 11, 2, 3, 1, 10, 12, 7, 4, 600, 600, 13, 4, 3, 3, 2]
    );
}

#[test]
fn calls() {
    assert_eq!(
        values(
            "u16 many(u8 a, u16 b, u8 c, u16 d, u16 e, u8 f, u16 g) {
                return a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6 + g * 7; }
             u16 sub(u16 a, u16 b) { return a - b; }
             u8 low(u8 a, u8 b, u8 c) { return a * 100 + b * 10 + c; }
             u16 add(u16 a, u16 b) { return a + b; }
             u16 (*op)(u16, u16) = sub;
             u16 apply(u16 (*f)(u16, u16), u16 x) { return f(x, 3) + (*f)(x, 1); }
             u16 (*ops[2])(u16, u16) = {add, &sub};
             u8 one = 1, two = 2; u16 big = 1000;",
            "out(many(1, 2, 3, 4, 5, 6, 7)); out(many(one, big, two, many(1,1,1,1,1,1,1), 0, 0, one));
             out(sub(sub(100, 30), sub(20, 5))); out(low(one, two, low(0, 0, 3)));
             out(low(low(0, 0, 1), one + 1, two)); out(op(10, 4)); op = add; out(op(10, 4));
             out(apply(sub, 50)); for (u8 i = 0; i < 2; i++) out(ops[i](big, two));
             out(low(two, low(0, one, 0), one));"
        ),
        [140, 2126, 55, 123, 122, 6, 14, 96, 1002, 998, 45]
    );
}

#[test]
fn recursion() {
    assert_eq!(
        values(
            "u16 fib(u8 n) { if (n < 2) return n; return fib(n - 1) + fib(n - 2); }
             u16 fact(u16 n) { return n ? n * fact(n - 1) : 1; }
             u8 is_odd(u8 n); u8 is_even(u8 n) { return n == 0 ? 1 : is_odd(n - 1); }
             u8 is_odd(u8 n) { return n == 0 ? 0 : is_even(n - 1); }
             u16 ack(u16 m, u16 n) { if (!m) return n + 1; if (!n) return ack(m - 1, 1);
                return ack(m - 1, ack(m, n - 1)); }
             u16 deep(u16 a, u16 b, u16 c, u16 d, u8 n) {
                if (!n) return a * 1000 + b * 100 + c * 10 + d; return deep(d, a, b, c, n - 1) + n - n; }",
            "out(fib(15)); out(fact(7)); out(is_even(9)); out(is_odd(9)); out(ack(2, 3));
             out(deep(1, 2, 3, 4, 1)); out(deep(1, 2, 3, 4, 4));"
        ),
        [610, 5040, 0, 1, 9, 4123, 1234]
    );
}

#[test]
fn assembly_is_called_without_wrapper() {
    let source = "
#include <cpc/types.h>
#include <stdio.h>
extern void out(u16 value __reg(hl)) __at(0xBE00);
extern u16 sum3(u8 a __reg(b), u16 b __reg(de), u8 c __reg(a)) __nops(7);
extern _Bool is_big(u8 x __reg(a)) __returns(carry);
extern _Bool is_seven(u8 x __reg(a)) __returns(zero);
extern u8 in_e(u16 x) __returns(e);
extern u16 in_bc(u16 x) __returns(bc);
extern u16 from_c(void);
extern u8 shared;
extern const u8 bytes[];
#include_asm \"test.asm\"
u8 x = 7; u16 a = 5;
static u16 hidden(u16 v) { return v * 2; }
u16 seen_from_asm(u16 v, u8 w) { return hidden(v) + w; }
u16 inline_asm(u16 value) {
    u16 result;
    __asm
        ld hl,(inline_asm.value) ; it is BASM: '#', ';' and \"'\" are not C
        ld de,#0100
        add hl,de
        ld (inline_asm.result),hl
    __endasm;
    return result;
}
void main(void) {
    out(sum3(x, a * 100, x + 1));
    if (is_big(200)) out(1);
    if (!is_big(x)) out(2);
    out(is_big(255)); out(is_seven(x)); out(is_seven(8)); out(is_seven(7) && is_big(x));
    out(in_e(0x1234)); out(in_bc(777)); out(from_c());
    shared++; out(shared); out(bytes[2]); out(inline_asm(3));
    puts(\"ok\");
}";
    let asm = "
sum3:
    ld l,a : ld h,0 : add hl,de
    ld e,b
.end
    ld d,0 : add hl,de
    ret
is_big: cp 100 : ccf : ret
is_seven: cp 7 : ret
in_e: ex de,hl : ret
in_bc: ld b,h : ld c,l : ret
from_c: ld hl,21 : ld a,3 : jp seen_from_asm
shared: db 9
bytes: db 1,2,3
";
    let run = run_files(&[("test.c", source), ("test.asm", asm)]);
    assert_eq!(
        run.values,
        [515, 1, 2, 1, 1, 0, 0, 0x34, 777, 45, 10, 3, 259]
    );
    assert_eq!(run.text, "ok\r\n");
}

#[test]
fn several_files() {
    let run = run_files(&[
        (
            "main.c",
            "#include \"shared.h\"\nstatic u8 f(void) { return 1; }
             void main(void) { out(f()); out(other()); out(counter); }"
        ),
        (
            "other.c",
            "#include \"shared.h\"\nu8 counter = 5; static u8 f(void) { return 2; }
             u8 other(void) { counter++; return f(); }"
        ),
        (
            "shared.h",
            "#pragma once\n#include <cpc/types.h>\n#include \"shared.h\"
             extern void out(u16 value __reg(hl)) __at(0xBE00);
             extern u8 counter; u8 other(void);"
        )
    ]);
    assert_eq!(run.values, [1, 2, 6]);
}

#[test]
fn preprocessor() {
    assert_eq!(
        values(
            "#define TWICE(x) ((x) * 2)
             #define GLUE(a, b) a ## b
             #define TEXT(x) #x
             #define SUM(first, ...) (first + sum2(__VA_ARGS__))
             #define LOOP LOOP + 1
             #if defined(__CPC__) && !defined(NOTHING) && (TWICE(3) == 6)
             u8 kept = 1;
             #elif 1
             #error not this one
             #else
             it's not C
             #endif
             #ifdef NOTHING
             #if 1
             #else
             #endif
             nothing
             #endif
             u8 LOOP1 = 4; u16 sum2(u16 a, u16 b) { return a + b; }",
            "out(kept); out(TWICE(1 + 2)); out(GLUE(ke, pt)); out(sizeof TEXT(a  + \"b\"));
             out(SUM(1, 2, 3)); out(GLUE(0x, 1F)); u8 LOOP1 = 7; out(GLUE(LOOP, 1)); out(__LINE__ > 20);
             out(TWICE
                 (TWICE(2)));"
        ),
        [1, 6, 1, 8, 6, 31, 7, 1, 8]
    );
}

#[test]
fn reserved_names_do_not_reach_the_assembler() {
    assert_eq!(
        values(
            "u8 a = 1; u8 hl = 2; u8 print = 3; u16 nop(u8 b) { u8 ret = b; u8 a = 4; return ret + a; }
             enum { org = 5 }; u16 sin = 6; u8 ix = 7;",
            "u8 ld = 7; out(a + hl + print); out(nop(a)); out(org); out(sin); out(ld); out(ix); out(nop(hl));"
        ),
        [6, 5, 5, 6, 7, 7, 6]
    );
}

#[test]
fn library() {
    let run = run(
        "#include <stdio.h>\n#include <string.h>\n#include <stdbool.h>
         u8 a[5] = \"abcd\", b[5];
         void main(void) { memcpy(b, a, 5); puts(b); memset(b, 'x', 3); puts(b);
            putchar('!'); putchar('\\n'); memset(b, 1, 0); memcpy(b, a, 0); puts(b);
            bool t = 256; out(t); }"
    );
    assert_eq!(run.text, "abcd\r\nxxxd\r\n!\r\nxxxd\r\n");
    assert_eq!(run.values, [1]);
}

#[test]
fn pointers_that_move_and_aligned_tables() {
    assert_eq!(
        values(
            "__align(256) u8 next[256]; u8 area[8]; u8 *p = area; u8 *t[1];
             u8 follow(u8 i) { u8 *q = next + i; *q = next[*q]; return *q; }",
            "for (u16 i = 0; i < 256; i++) next[i] = i * 3 + 1;
             out(follow(10)); out(next[10]); out(follow(85));
             *p++ = 5; *p++ = 6; *p = 7; out(p - area); out(*--p); out(*--p); out(*++p);
             t[0] = area + 2; out(*--t[0]); out(t[0] - area); out(*p--); out(p - area);"
        ),
        [94, 94, 1, 2, 6, 5, 6, 6, 1, 6, 0]
    );
}

#[test]
fn bytes_of_the_mode_0() {
    assert_eq!(
        values(
            "#include <cpc/hardware.h>
             u8 left = 5; static const u8 both = mode0_pixels(15, 15);",
            "out(mode0_pixels(1, 0)); out(mode0_pixels(0, 2)); out(both); out(mode0_pixels(left, 8));"
        ),
        [0x80, 0x04, 0xFF, 0xA1]
    );
}

#[test]
fn copies_of_a_known_size() {
    assert_eq!(
        values(
            "#include <string.h>
             u8 a[6] = \"abcde\", b[6], c[300]; u8 *p = b; u8 made[6];
             __compile_time void make(void) { memcpy(made, a + 1, 3); }
             static void copy(u8 *to, u8 size) { memcpy(to, a, size); }",
            "out((u8 *)memcpy(p + 1, a, 4) - b); out(b[0]); out(b[4]); out(b[5]);
             p = memcpy(c, b, 2); out(*++p); copy(c + 9, 2); out(c[10]); out(c[11]);
             memcpy(c + 1, c, sizeof c - 1); out(c[299]); out(made[2]);"
        ),
        [1, 0, 100, 0, 97, 98, 0, 0, 100]
    );
    assert_eq!(
        values(
            "#include <cpc/hardware.h>
             u8 a[6] = \"abcde\", b[6]; volatile u16 size = 3;",
            "fast_copy(b, a, 5); out(b[4]); fast_copy(b + 1, a, size); out(b[3]); out(b[4]);"
        ),
        [101, 99, 101]
    );
    // the one of the user is respected
    let run = run_files(&[
        (
            "main.c",
            "#include <cpc/types.h>\n#include <string.h>\n#include_asm \"my.asm\"
             extern void out(u16 value __reg(hl)) __at(0xBE00);
             u8 t[3]; void main(void) { memcpy(t, t, 2); out(t[0]); }"
        ),
        ("my.asm", "memcpy:\n ld (hl),77\n ret\n")
    ]);
    assert_eq!(run.values, [77]);
}

#[test]
fn files_as_numbers() {
    let run = run_files(&[
        (
            "main.c",
            "#include <cpc/types.h>
             extern void out(u16 value __reg(hl)) __at(0xBE00);
             const u8 t[] = {\n#embed \"data.bin\"\n, 7};
             void main(void) { out(sizeof t); out(t[0]); out(t[2]); out(t[3]); }"
        ),
        ("data.bin", "A\n~")
    ]);
    assert_eq!(run.values, [4, 65, 126, 7]);
}

#[test]
fn files_made_on_windows() {
    let run = run_files(&[
        (
            "main.c",
            "#include <stdio.h>\r\n#define LONG(a) \\\r\n  puts(a)\r\n#include_asm \"code.asm\"\r\n\
             extern void one(void);\r\nvoid main(void) {\r\n LONG(\"a\");\r\n __asm\r\n  call one\r\n\
             __endasm;\r\n}\r\n"
        ),
        ("code.asm", "one:\r\n ld a,'b'\r\n jp #bb5a\r\n")
    ]);
    assert_eq!(run.text, "a\r\nb");
}

#[test]
fn only_what_is_used_is_in_the_program() {
    let source = "
#include <stdio.h>
#define DEBUG 0
unsigned char table[5000]; unsigned char r;
void log_it(void) { puts(\"debug\"); }
void unused(void) { log_it(); }
unsigned char from_asm(void) { return 3; }
void main(void) {
    if (DEBUG) { unused(); }
    while (0) unused();
    DEBUG ? log_it() : (void)0;
    __asm
        call from_asm
    __endasm;
    for (;;) { if (r == 0) { putchar('k'); return; unused(); } }
    log_it();
}";
    let (code, asm) = common::with_stack(move || {
        common::compile(&[("test.c", source)], true, true).unwrap_or_else(|e| panic!("{e}"))
    });
    for gone in [
        "log_it:", "unused:", "table:", "puts:", "__str0:", "__rt_div"
    ] {
        assert!(!asm.contains(gone), "{gone} is in:\n{asm}");
    }
    assert!(asm.contains("from_asm:"), "the assembly uses it:\n{asm}");
    assert!(code.len() < 60, "{} bytes", code.len());
    assert_eq!(common::execute(&code).text, "k");
}

#[test]
fn assembly_is_kept_where_c_cannot_go() {
    assert_eq!(
        values(
            "extern const u8 hidden[];",
            "out(hidden[1]); return;
             __asm
             hidden: db 5,6
             __endasm;"
        ),
        [6]
    );
}

#[test]
fn tables_are_computed_while_compiling() {
    let source = "
u16 squares[16]; u8 reversed[256]; const u8 *lines[3]; u8 screen[3][80]; u8 seed = 3; u16 total;
u8 counter(void) { static u8 n = 10; return n++; }
static u8 reverse(u8 x) {
    u8 r = 0;
    for (u8 i = 0; i < 8; i++) { r = (r << 1) | (x & 1); x >>= 1; }
    return r;
}
__compile_time void make_squares(void) { for (u8 i = 0; i < 16; i++) squares[i] = i * i * seed; seed++; }
__compile_time void make_others(void)
{
    u8 i = 0;
    do reversed[i] = reverse(i); while (++i);
    for (i = 0; i < 3; i++) lines[i] = screen[i] + 2;
    for (u16 *p = squares; p < squares + 16; p++) total += *p;
    counter();
}
void main(void) {
    out(squares[15]); out(reversed[1]); out(reversed[0x35]); out(seed); out(total);
    out(lines[2] - screen[0]); out(counter());
}";
    assert_eq!(run(source).values, [675, 128, 0xAC, 4, 3720, 162, 11]);
    let source = format!("{}{source}", common::PRELUDE);
    let asm = common::with_stack(move || {
        common::compile(&[("test.c", &source)], false, false)
            .unwrap()
            .1
    });
    assert!(!asm.contains("make_") && !asm.contains("reverse:"), "{asm}");
}

#[test]
fn calls_are_computed_while_compiling() {
    let source = "
extern void out(unsigned v __reg(hl)) __at(0xBE00);
unsigned char global = 1;
unsigned fact(unsigned n) { return n ? n * fact(n - 1) : 1; }
unsigned length(const char *s) { unsigned n = 0; while (s[n]) n++; return n; }
unsigned hello(void) { return length(\"hello\"); }
unsigned address(unsigned x, unsigned y) { return 0xC000 + (y / 8) * 80 + (y % 8) * 2048 + x; }
unsigned impure(unsigned x) { return x + global; }
unsigned endless(unsigned x) { while (x) global = 2; return 1; }
void wait(unsigned char n) { while (n) n--; }
void main(void) {
    out(fact(7) + 1); out(hello()); out(address(3, 9));
    if (fact(3) != 6) out(99);
    out(impure(1)); wait(5); if (global == 9) endless(1);
}";
    let (code, asm) = common::with_stack(move || {
        common::compile(&[("test.c", source)], true, true).unwrap_or_else(|e| panic!("{e}"))
    });
    assert_eq!(common::execute(&code).values, [5041, 5, 0xC853, 2]);
    for gone in [
        "fact:", "length:", "hello:", "address:", "__rt_", "ld hl,99"
    ] {
        assert!(!asm.contains(gone), "{gone} is in:\n{asm}");
    }
    // what waits still does, wherever its code is
    for kept in ["(global)", "void wait(", "unsigned endless("] {
        assert!(asm.contains(kept), "{kept} is not in:\n{asm}");
    }
}

//! Bugs found by a review of the front end, one test for each

mod common;
use camino_tempfile::tempdir;
use common::{PRELUDE, error, values, warnings, with_stack};
use cpclib_cc::{Options, build};

#[test]
fn an_argument_is_read_before_its_address_is_used() {
    // only the call itself takes the address
    assert_eq!(
        values(
            "u16 r; void set(u16 *p, u16 v) { *p = 5; r = v; }
             u16 get(u16 *p, u16 v) { *p = 6; return v; }
             u16 loop(u16 *p, u16 v) { u8 i; for (i = 0; i < 3; i++) *p += 1; return v; }",
            "u16 x = 1; set(&x, x); out(r); out(x);
             u16 y = 2; out(get(&y, y)); out(y);
             u16 z = 3; out(loop(&z, z)); out(z);"
        ),
        [1, 5, 2, 6, 3, 6]
    );
}

#[test]
fn an_argument_read_with_another_size() {
    assert_eq!(
        values(
            "volatile u16 w = 0x1234; volatile u8 b = 0x56;
             u8 high(u16 v) { return ((u8 *)&v)[1]; } u8 low(u16 v) { return *(u8 *)&v; }
             u16 wide(u8 v) { return *(u16 *)&v; } u8 after(u16 v) { return ((u8 *)&v)[2]; }",
            "u16 x = w; u8 y = b; out(high(x)); out(low(x)); out(high(0x789A));
             // what is beyond is not known, but it is not an error
             out(wide(y) & 255); out(wide(7) & 255); out(after(x) & 0); out(after(1) & 0);"
        ),
        [0x12, 0x34, 0x78, 0x56, 7, 0, 0]
    );
}

/// The assembly source of a program for a snapshot, that can have banks
fn assembly(source: &str) -> String {
    let source = format!("{PRELUDE}{source}");
    with_stack(move || {
        let dir = tempdir().unwrap();
        let input = dir.path().join("test.c");
        fs_err::write(&input, source).unwrap();
        let output = dir.path().join("test.asm");
        let options = Options {
            inputs: vec![input],
            org: 0x8000,
            ..Default::default()
        };
        build(&options, &output).unwrap_or_else(|e| panic!("{e}"));
        fs_err::read_to_string(output).unwrap()
    })
}

#[test]
fn a_bank_does_not_remove_itself() {
    let asm = assembly(
        "#include <cpc/hardware.h>
         __bank(0xC5) static u8 map[4] = {1, 2, 3, 4};
         static u8 half(u8 x) { return x >> 1; }
         static u8 read(u8 i) { u8 old = set_bank(0xC5); u8 v = map[i]; set_bank(old); return v; }
         __bank(0xC4) void draw(u8 x) { out(read(half(x))); }
         void main(void) { draw(2); }"
    );
    let (central, bank) = asm.split_once("bank #c4").expect("there is a bank");
    let (bank, _) = bank.split_once("bank #c5").expect("there are two banks");
    assert!(
        central.contains("call set_bank") && !bank.contains("call set_bank"),
        "{asm}"
    );
    // the other ones are still copied there
    assert!(!asm.contains("half:"), "{asm}");
}

#[test]
fn what_an_interrupt_shares_gets_no_variable() {
    let asm = assembly(
        "#include <cpc/hardware.h>
         extern u8 input(void);
         u8 g, h, t[10];
         static u8 choice(void) { if (g & 1) return h + 1; if (h & 2) return g; return 4; }
         void work(void) { t[g] = choice() + input(); }
         __interrupt void tick(void) { work(); }
         void main(void) { __bare_metal { set_interrupt(tick); work(); } }"
    );
    assert!(!asm.contains("work.__"), "{asm}");
}

#[test]
fn an_interrupt_does_not_change_the_arguments_of_a_routine() {
    let message = error(
        "#include <cpc/hardware.h>
         extern void line(u16 a, u16 b, u16 c, u16 d);
         __interrupt void tick(void) { line(1, 2, 3, 4); }
         void main(void) { __bare_metal { set_interrupt(tick); line(5, 6, 7, 8); } }"
    );
    assert!(
        message.contains("`line` is used by the interrupt"),
        "{message}"
    );
}

#[test]
fn constants_of_a_signed_byte() {
    assert_eq!(
        values(
            "enum { M = (i8)-1, N }; volatile i16 v = -1;
             u8 f(i16 x) { switch (x) { case (i8)-1: return 1; case 255: return 2; } return 3; }",
            "out(f(v)); v = 255; out(f(v)); out(M); out(N);"
        ),
        [1, 2, 0xFFFF, 0]
    );
}

#[test]
fn elements_that_are_given_twice() {
    assert_eq!(
        values(
            "u8 k; union { u8 *p; u8 b; struct { u8 l, h; } s; } v = {.p = &k, .b = 1}, w = {.p = &k, .s = {2, 3}};
             u16 g(void) { return 9; }",
            "out(v.s.l); out(w.s.l); out(w.s.h);
             u16 t[2] = {[0] = g(), [1] = 2, [0] = 1}; out(t[0]); u16 q[2] = {[0] = 1, [0] = g()}; out(q[0]);"
        ),
        [1, 2, 3, 1, 9]
    );
    let message = error("u8 t[] = {[65535] = 1}; void main(void) { }");
    assert!(message.contains("does not fit in the memory"), "{message}");
}

#[test]
fn declarations_in_a_function() {
    assert_eq!(
        values(
            "struct node { struct node *next; u8 v; };",
            "extern u16 later; extern u16 later; extern u8 table[]; out(later); out(table[1]);
             static struct node a = {&a, 3}; out(a.next->v);
             static u8 t[] = {1, 2, sizeof(a)}; out(sizeof t); out(t[2]);
             } u16 later = 8; u8 table[2] = {5, 6}; void other(void) {"
        ),
        [8, 6, 3, 3, 3]
    );
}

#[test]
fn attributes_are_not_ignored() {
    assert_eq!(
        values(
            "void hello(void) { out(1); } void (*vector)(void) __at(0x9000); u16 (sum)(u16 a) { return a + 1; }
             extern void (output)(u16 v __reg(hl)) __at(0xBE00); __align(256) void (*t[2])(void);
             typedef void handler(void); handler *p = hello; void (*(*pp))(void) = &p;",
            "vector = hello; out((u16)&vector); vector(); output(sum(2)); out((u16)t & 255); (*pp)();"
        ),
        [0x9000, 1, 3, 0, 1]
    );
    for bad in [
        "__bare int x;",
        "inline u8 x;",
        "__firmware void (*p)(void);",
        "u8 x __clobbers(a);",
        "struct s { u8 x __at(4); };",
        "struct s { __align(4) u8 x; };",
        "void f(u8 x __at(4));",
        "typedef __align(256) u8 page[256];",
        "u8 x = sizeof(u8 __at(4));"
    ] {
        let message = error(&format!("{bad} void main(void) {{ }}"));
        assert!(message.contains("attribute is for"), "{bad}: {message}");
    }
    // the attribute of the type is the one of the function
    let message = error(
        "typedef __bare void effect(void); effect f; void main(void) { f(); } void f(void) { }"
    );
    assert!(message.contains("`f` is `__bare`"), "{message}");
}

#[test]
fn several_routines_at_the_same_address() {
    let message = error(
        "extern void read_line(void) __at(0xBB06); extern u8 wait_key(void) __at(0xBB06) __firmware;
         void main(void) { __bare_metal { wait_key(); } }"
    );
    assert!(
        message.contains("`wait_key` needs the firmware"),
        "{message}"
    );
    let message = error(
        "extern void read_line(void) __at(0xBB06); extern u8 wait_key(void) __at(0xBB06) __firmware;
         void main(void) { __bare_metal { (*(void (*)(void))0xBB06)(); } }"
    );
    assert!(message.contains("needs the firmware"), "{message}");
}

#[test]
fn a_struct_is_partly_filled_while_compiling() {
    assert_eq!(
        values(
            "struct s { u8 a, b; } g, h; __compile_time void make(void) { struct s x; x.a = 4; g = x; }",
            "out(g.a);"
        ),
        [4]
    );
}

#[test]
fn designators_in_designators() {
    assert_eq!(
        values(
            "struct p { u8 x; u16 y; }; u8 text[] = {\"ab\",};
             struct { u8 k; struct p size; u8 t[3]; union { u8 low; u16 all; }; u8 end; } s =
                {.size.y = 500, .t[1] = 5, .size.x = 3, .all = 300, .end = 9};
             struct p all[] = {[1].y = 7, [0] = {1, 2}, {3}, [2].x = 4};",
            "out(sizeof text); out(s.k); out(s.size.x); out(s.size.y); out(s.t[0]); out(s.t[1]); out(s.all); out(s.end);
             out(sizeof all / sizeof(struct p)); out(all[0].y); out(all[1].x); out(all[1].y); out(all[2].x);
             u8 n = 6; struct { struct p size; u8 t[2]; } l = {.t[1] = n, .size.x = 1}; out(l.t[1]); out(l.size.x);"
        ),
        [3, 0, 3, 500, 0, 5, 300, 9, 3, 2, 3, 0, 4, 6, 1]
    );
    for (value, expected) in [
        ("{.t[1] = 1, 2}", "a designator is expected"),
        ("{.x = 1, 2}", "a designator is expected"),
        ("{.t[3] = 1}", "not an index"),
        ("{.t.x = 1}", "no member is named `x`"),
        ("{.n[1] = 1}", "is not an array")
    ] {
        let message = error(&format!(
            "struct {{ struct {{ u8 x, y; }}; u8 n; u8 t[3]; u8 m; }} s = {value}; void main(void) {{ }}"
        ));
        assert!(message.contains(expected), "{value}: {message}");
    }
}

#[test]
fn distances_are_constant() {
    assert_eq!(
        values(
            "struct p { u8 x; u16 y; } t[4]; i16 n = &t[1] - &t[3]; u8 a[&t[2].y - &t[0].y];",
            "out(n); out(sizeof a);"
        ),
        [0xFFFE, 3]
    );
}

#[test]
fn declarators_that_are_too_deep() {
    let deep = |n: usize| format!("u8 {}x{}", "(".repeat(n), ")".repeat(n));
    assert_eq!(values(&format!("{} = 4;", deep(50)), "out(x);"), [4]);
    let message = error(&format!("{}; void main(void) {{ }}", deep(3000)));
    assert!(message.contains("nested too deeply"), "{message}");
}

#[test]
fn a_macro_gives_its_arguments_to_the_assembly() {
    assert_eq!(
        values(
            "#define RED 3\n#define SHOW(n, more) do { __asm ld hl,n : ld de,more : add hl,de : call #be00 __endasm; } while (0)\n
             u8 t[4] = {7};\n#define GET(x) __asm ld a,(x) : ld l,a : ld h,0 : call #be00 __endasm",
            "SHOW(RED, 0x10); SHOW(1000, RED*2); GET(t);"
        ),
        [19, 1006, 7]
    );
}

#[test]
fn what_is_surely_a_mistake() {
    for (source, expected) in [
        (
            "void f(void) { for (u8 i = 0; i < 300; i++) ; }",
            "always true: `unsigned char` goes from 0 to 255, and the other operand is 300"
        ),
        ("i8 k; _Bool f(void) { return 0xFF == k; }", "always false"),
        ("u8 k; _Bool f(void) { return k > -1; }", "always true"),
        (
            "u8 x = 300;",
            "300 does not fit in `unsigned char`: 44 is kept"
        ),
        (
            "i8 x = -1000;",
            "-1000 does not fit in `signed char`: 24 is kept"
        ),
        (
            "void f(u8 x) { } void g(void) { f(0x1234); }",
            "4660 does not fit"
        ),
        (
            "u8 f(u8 x) { if (x) return 1; }",
            "`f` may end without `return`"
        ),
        (
            "u8 f(u8 x) { switch (x) { case 1: return 1; } }",
            "`f` may end"
        ),
        ("u8 f(u8 x) { while (1) { if (x) break; } }", "`f` may end"),
        (
            "i32 x = 89 * 4096;",
            "364544 does not fit in 16 bits: write `L`"
        ),
        ("int x = -30000 - 3000;", "-33000 does not fit in 16 bits"),
        (
            "i32 x = 2000000000 + 2000000000;",
            "4000000000 does not fit in 32 bits"
        )
    ] {
        let said = warnings(&format!("{source} void main(void) {{ }}"));
        assert!(said.contains(expected), "{source}: {said}");
    }
    let said = warnings(
        "u8 a = -1, b = ~0xF0, c = 255; i8 d = 0xFF, e = -128; u8 f = (u8)300; _Bool g = 300;
         u8 asm_result(void) { __asm ld a,5 __endasm; }
         u8 loop(u8 x) { while (1) if (x--) return 1; }
         u8 cases(u8 x) { switch (x) { case 1: return 1; default: return 2; } }
         u8 both(u8 x) { if (x) return 1; else return 2; }
         _Bool close(u8 x, i8 y) { return x >= 0 || x < 256u - 1 || y == -128 || y < 200u || x + 1 == 256; }
         i32 big = 89L * 4096; u16 turn = 0xFFFF + 1; int last = 181 * 181;
         int main(void) { a += 300; a = a + 1000; }"
    );
    assert_eq!(said, "");
}

#[test]
fn extern_after_static() {
    assert_eq!(
        values(
            "static u8 x; extern u8 x; static u8 x = 5; u8 get(void) { extern u8 x; return x; }",
            "x++; out(get());"
        ),
        [6]
    );
}

#[test]
fn an_undefined_variable_is_shown_in_c() {
    let message = error("extern u8 nowhere; extern u8 unused; void main(void) { out(nowhere); }");
    assert!(
        message.contains("`nowhere` is used") && message.contains("test.c:"),
        "{message}"
    );
}

#[test]
fn static_assertions() {
    assert_eq!(
        values(
            "u8 map[512]; _Static_assert(sizeof map == 512, \"two \" \"pages\"); _Static_assert(1);",
            "_Static_assert(-1 < 0); int x = {5,}; out(x);"
        ),
        [5]
    );
    for (source, expected) in [
        (
            "_Static_assert(sizeof(int) == 4, \"int has 32 bits\");",
            "int has 32 bits"
        ),
        ("u8 x; _Static_assert(x);", "a constant is expected"),
        ("_Static_assert(0);", "this is false"),
        ("_Static_assert(0, 1);", "a message is expected")
    ] {
        let message = error(&format!("{source} void main(void) {{ }}"));
        assert!(message.contains(expected), "{source}: {message}");
    }
}

#[test]
fn constexpr_and_bool() {
    assert_eq!(
        values(
            "constexpr u8 width = 80, height = 200; constexpr i32 big = -70000; u8 table[width / 8];
             constexpr u8 *screen = (u8 *)0xC000;
             constexpr u8 squares[2][2] = {{0, 1}, {4, 9}};
             constexpr u16 line(u8 y) { return 0xC000 + y / 8 * width + y % 8 * 2048; }
             constexpr u16 fact(u16 n) { return n ? n * fact(n - 1) : 1; }
             u16 lines[] = {line(0), line(9), squares[0][0] ? 1 : fact(5)};
             static_assert(line(8) == 0xC050 && fact(3) == 6, \"known\");
             bool ready = true; bool is_big(i32 x) { return x < -width; }
             u8 f(u8 x) { switch (x) { case width: return 1; } constexpr u8 width = 3; return width; }",
            "constexpr u8 two = fact(2); constexpr u8 local[] = {7, 8, 9}; bool no = false;
             out(sizeof table); out(lines[1]); out(lines[2]); out((u16)(screen + two));
             out(squares[1][1]); out(local[two]); out(ready + no); out(is_big(big)); out(f(80)); out(f(0));
             out(sizeof height); out(sizeof true);"
        ),
        [10, 0xC850, 120, 0xC002, 9, 9, 1, 1, 1, 3, 1, 1]
    );
    // these names can still be the ones of the program
    assert_eq!(
        values(
            "typedef u16 bool; enum { false, true = 5 }; u8 constexpr_ = 1;",
            "bool x = 300; out(x + true); out(sizeof x);"
        ),
        [305, 2]
    );
    for (source, expected) in [
        ("constexpr u8 x;", "a `constexpr` needs its value"),
        ("u8 y; constexpr u8 x = y;", "a constant is expected"),
        ("extern constexpr u8 x;", "does not go with"),
        (
            "void f(constexpr u8 x) { }",
            "`constexpr` is for a variable"
        ),
        ("constexpr u8 x = 1; u8 *p = &x;", "this has no address"),
        (
            "constexpr u8 x = 1; void f(void) { x = 2; }",
            "cannot be modified"
        ),
        ("__align(4) constexpr u8 x = 1;", "is not in the memory"),
        (
            "u8 v; u8 f(u8 a) { return v + a; } constexpr u8 x = f(1);",
            "this has to be known while compiling"
        ),
        ("u8 f(u8 a); u8 x = f(1);", "this has to be known"),
        ("u8 f(u8 a) { return a; } u8 y; u8 x = f(y);", "constant")
    ] {
        let message = error(&format!("{source} void main(void) {{ }}"));
        assert!(message.contains(expected), "{source}: {message}");
    }
}

#[test]
fn const_is_enforced() {
    for source in [
        "const u8 x = 1; void f(void) { x = 2; }",
        "const u8 x = 1; void f(void) { x++; }",
        "const u8 t[2] = {1, 2}; void f(void) { t[1] += 2; }",
        "void f(const u8 *p) { *p = 2; }",
        "void f(u8 *const p) { p++; }",
        "void f(const u8 x) { x = 1; }",
        "struct s { u8 a[2]; }; void f(const struct s *p) { p->a[1] = 2; }",
        "struct s { const u8 a; u8 b; }; void f(struct s *p) { p->b = 1; p->a = 2; }",
        "typedef u8 row[3]; const row t = {1}; void f(void) { t[0] = 2; }",
        "const volatile u8 x = 1; void f(void) { x = 2; }"
    ] {
        let message = error(&format!("{source} void main(void) {{ }}"));
        assert!(message.contains("this is `const`"), "{source}: {message}");
    }
    for (source, expected) in [
        (
            "const u8 t[2]; u8 *p = t;",
            "`const` is lost: `const unsigned char *` is given as a `unsigned char *`"
        ),
        (
            "void g(u8 *p) { } const u8 x = 1; void f(void) { g(&x); }",
            "`const` is lost"
        )
    ] {
        let said = warnings(&format!("{source} void main(void) {{ }}"));
        assert!(said.contains(expected), "{source}: {said}");
    }
    let said = warnings(
        "#include <string.h>
         const u8 t[2] = {1, 2}, *p = t; const u8 *const all[] = {t, t + 1}; u8 to[2];
         const char *name = \"a\"; u8 *q = (u8 *)t; static const u8 *const *next = all;
         const u8 *first(const u8 *a, u8 *b, u8 c) { p = b; next++; return c ? a : b; }
         void f(void) { memcpy(to, t, 2); const u8 x = 3; u8 *const r = to; *r = x; p++; }
         static const u8 made[4]; __compile_time void make(void) { u8 *m = made; *m = 1; made[1] = 2; }
         void main(void) { }"
    );
    assert_eq!(said, "");
    assert_eq!(
        values(
            "static const u8 made[3]; __compile_time void make(void) { for (u8 i = 0; i < 3; i++) made[i] = i * 5; }
             u8 at(u8 i) { return made[i]; }",
            "out(at(2)); const u8 k = at(1); out(k);"
        ),
        [10, 5]
    );
}

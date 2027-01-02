//! Programs the code generator or the optimiser got wrong, one test for each

mod common;
use common::{PRELUDE, compile, error, execute_with, run, run_files, values, with_stack};

/// The assembly source of a program, optimised
fn assembly(source: &str) -> String {
    let source = format!("{PRELUDE}{source}");
    with_stack(move || {
        compile(&[("test.c", &source)], true, true)
            .unwrap_or_else(|e| panic!("{e}"))
            .1
    })
}

/// What is between two lines
fn part<'a>(asm: &'a str, from: &str, to: &str) -> &'a str {
    let after = asm.split_once(from).expect(from).1;
    after.split_once(to).map_or(after, |(part, _)| part)
}

/// Both lives of `x` have the same place in memory: the second 5 is not already there
#[test]
fn the_lives_of_a_variable_share_its_memory() {
    assert_eq!(
        values(
            "volatile u8 one = 1;
             void f(u8 c) { u8 x = 5; if (c) { x = 6; out(1); out(x); x = 5; } out(2); out(x); out(x); }",
            "f(one); f(0); f(one + 1);"
        ),
        [1, 6, 2, 5, 5, 2, 5, 5, 1, 6, 2, 5, 5]
    );
}

#[test]
fn words_in_ix_and_iy() {
    let source = "
extern void out(unsigned value __reg(hl)) __at(0xBE00);
extern void eat(unsigned x __reg(ix)) __clobbers(af);
volatile unsigned char one = 1; unsigned sum;
unsigned f(unsigned x __reg(ix), unsigned h __reg(iy)) {
    unsigned t = 0;
    for (unsigned char i = 0; i < 3; i++) { t += x; x++; h += 2; }
    return t + h;
}
unsigned (*volatile by_address)(unsigned x __reg(ix), unsigned h __reg(iy)) = f;
#include_asm \"eat.asm\"
void main(void) {
    unsigned a = one + 1000;
    eat(a); eat(a + 1); a++; eat(a);
    out(sum); out(by_address(one + 50, one + 7));
}";
    let eat = "
eat:
    push hl : push de
    push ix : pop de
    ld hl,(sum) : add hl,hl : add hl,de : ld (sum),hl
    pop de : pop hl
    ret
";
    assert_eq!(
        run_files(&[("test.c", source), ("eat.asm", eat)]).values,
        [7010, 170]
    );
}

/// `add hl,de` does not modify A, but it modifies the carry
#[test]
fn an_interrupt_gives_back_the_flags() {
    let asm = assembly(
        "#include <cpc/hardware.h>
volatile u16 w; u8 b;
__interrupt void sum(void) { w = w + 300; }
__interrupt void nothing(void) { b = 1; }
void main(void) { __bare_metal { set_interrupt(sum); set_interrupt(nothing); } }"
    );
    assert!(part(&asm, "\nsum:\n", "ret").contains("push af"), "{asm}");
}

/// The exact parts may use IX and IY, also in a function that the interrupt calls
#[test]
fn an_interrupt_gives_back_the_index_registers() {
    let program = |body: &str| {
        assembly(&format!(
            "#include <cpc/hardware.h>
u8 b; void twice(void) {{ b++; {body} b++; }}
__interrupt void tick(void) {{ twice(); twice(); }}
void main(void) {{ __bare_metal {{ set_interrupt(tick); }} }}"
        ))
    };
    let saves = |asm: &str| part(asm, "\ntick:\n", "ret").contains("push ix");
    let (exact, other) = (program("__exact(40) { b += 2; }"), program("b += 2;"));
    assert!(saves(&exact), "{exact}");
    assert!(!saves(&other), "{other}");
}

/// Only what the exact part calls lasts always the same
#[test]
fn what_is_called_outside_of_an_exact_part_is_not_padded() {
    let asm = assembly(
        "volatile u8 a; u8 table[40];
         void slow(void) { if (a) for (u8 i = 0; i < 40; i++) table[i] += a; }
         void fast(void) { if (a) a++; }
         void main(void) { for (;;) { slow(); __exact(100) { fast(); } slow(); } }"
    );
    // the side that does nothing waits in `fast`, and not in `slow`
    let slow = part(&asm, "\nslow:\n", "ret");
    assert!(!slow.contains("djnz $") && !slow.contains("nop"), "{asm}");
}

/// The flags of `dec a` are used, and not those of the `inc a` that gives the old value
#[test]
fn the_old_value_of_a_counter_and_its_test() {
    assert_eq!(
        values(
            "u8 g;
             void down(u8 n) { out(n); g = n--; if (n) out(500); else out(600); out(n); out(g); }
             void up(u8 n) { out(n); g = n++; if (!n) out(500); else out(600); out(n); out(g); }",
            "down(0); down(1); up(255); up(0);"
        ),
        [0, 500, 255, 0, 1, 600, 0, 1, 255, 500, 0, 255, 0, 600, 1, 0]
    );
}

#[test]
fn a_volatile_second_operand_is_read() {
    let asm = assembly(
        "extern volatile u8 a __at(0xBE40); extern volatile u8 b __at(0xBE41);
         extern volatile u16 c __at(0xBE42); extern volatile u16 d __at(0xBE44);
         void main(void) { u8 x = a + b; u16 y = c + d; }"
    );
    let main = part(&asm, "\nmain:\n", "ret");
    for address in [0xBE40, 0xBE41, 0xBE42, 0xBE44] {
        assert!(main.contains(&address.to_string()), "{main}");
    }
}

/// The address of a call by pointer is written in the instruction when HL is an argument:
/// an interrupt would change it
#[test]
fn calls_by_pointer_shared_with_an_interrupt() {
    let source = |functions: &str, types: &str, arguments: &str| {
        format!(
            "#include <cpc/hardware.h>
volatile u16 a, b, in_tick; volatile u8 state;
{functions}
void (*volatile steps[2])({types}) = {{first, second}};
void step(void) {{ a = a + 1; a = a - 1; a = a + 2; a = a - 2; a = a + 3; a = a - 3; steps[state]({arguments}); }}
__interrupt void tick(void) {{ in_tick = in_tick + 1; state = 1; step(); state = 0; }}
void main(void) {{ __bare_metal {{
    set_interrupt(tick); for (u16 i = 0; i < 300; i++) steps[0]({arguments}); step(); disable_interrupts();
}} out(b == in_tick); }}"
        )
    };
    let message = error(&source(
        "extern void first(u16 x), second(u16 x);",
        "u16 x",
        "1"
    ));
    assert!(
        message.contains("`step` is used by the interrupt"),
        "{message}"
    );
    let source = format!(
        "{PRELUDE}{}",
        source(
            "void first(void) { a = a + 1; } void second(void) { b = b + 1; }",
            "void",
            ""
        )
    );
    with_stack(move || {
        for optimise in [false, true] {
            let (code, asm) =
                compile(&[("t.c", &source)], optimise, true).unwrap_or_else(|e| panic!("{e}"));
            for period in [97, 211, 503] {
                let values = execute_with(&code, Some(period)).values;
                assert_eq!(values[0], 1, "{asm}");
            }
            assert!(!optimise || asm.contains("jp (hl)"), "{asm}");
        }
    });
}

/// The pair that a variable uses during a loop is needed by another one after it
#[test]
fn the_pair_of_a_loop_is_still_needed_after_it() {
    let run = run_files(&[
        (
            "main.c",
            &format!(
                "{PRELUDE}
extern void accumulate(u16 x __reg(iy)) __clobbers(af);
extern u16 mix(u16 x __reg(ix), u8 y __reg(l)) __returns(bc) __clobbers(af);
#include_asm \"routines.asm\"
u32 big = 100000; i32 start = -70000; volatile u32 seen; u16 total;
u16 f(void) {{
    u8 v = (u16)(big >> 16) + 1;
    u32 l = (u32)start + v;
    v = mix((u8)(l >> 8), 255);
    for (u8 i = 4; i; i--) {{
        accumulate(v * i);
        u8 j = 3;
        do {{
            u8 k = 3;
            seen;
            do {{ l &= l; v = 255; }} while (--k);
        }} while (--j);
    }}
    return 7;
}}
void main(void) {{ out(f()); out(total); }}"
            )
        ),
        (
            "routines.asm",
            "accumulate: push hl : push de : ld hl,(total) : add hl,hl : push iy : pop de : add hl,de
 ld (total),hl : pop de : pop hl : ret
mix: push ix : pop bc : ld a,c : xor l : ld c,a : ret\n"
        )
    ]);
    assert_eq!(run.values, [7, 4879]);
}

#[test]
fn names_of_registers() {
    let source = "volatile u8 b = 3; u8 c[3] = {1, 2, 3}; u16 h[2] = {400, 500}, hl = 9, sp = 7;
        void main(void) { h[b & 1] += c[b - 1] + hl; out(h[1]); out(sp); }";
    assert!(assembly(source).contains("user_h:"));
    assert_eq!(run(source).values, [512, 7]);
}

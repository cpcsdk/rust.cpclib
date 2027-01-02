//! Programs the code generator or the optimiser got wrong, one test for each

mod common;
use common::{PRELUDE, compile, error, run_files, values, with_stack};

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

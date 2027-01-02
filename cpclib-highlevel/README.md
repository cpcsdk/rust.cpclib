# C for the Amstrad CPC

`cpcc` compiles C into one BASM source, and BASM builds the snapshot, the disc
or the binary. There is no linker and no change in the syntax of BASM. Assembly
is not hidden: the generated source is always written beside the result, with
the lines of C as comments, and C and assembly use each other's labels.

```sh
cargo run -p cpclib-cc -- main.c other.c -o demo.sna     # or .dsk, .bin, .asm
```

The assembly source has the name of the output with `.asm`: a file of yours is never
overwritten, and a disc that exists keeps its other files.

`PLAN.md` explains the design and what comes next. A complete program is in
[`cpclib-cc/examples/mixed`](cpclib-cc/examples/mixed): the firmware prints, a
raster in assembly runs without it, and the firmware prints again.

## Assembly

```c
#include_asm "raster.asm"                       // a plain BASM file

extern void set_border(u8 ink __reg(a)) __clobbers(bc) __nops(11);
extern _Bool load_part(u8 n __reg(a)) __returns(carry);
extern const u8 sprites[];                      // a label
extern void TXT_OUTPUT(u8 c __reg(a)) __at(0xBB5A) __firmware;
```

- `__reg(r)` gives the register of an argument and `__returns(r)` the one of the
  result (`carry` and `zero` are possible). The call is the loading of the
  registers and a `call`: there is no wrapper.
- `__clobbers` is only read for now: the generated code keeps nothing in registers
  during a call.
- `__nops(n)` is verified by BASM, from the label to the local label `.end` the
  routine has to define.
- Without `__reg`, the first word is in `hl`, the next ones in `de` and `bc`; the
  first byte is in `a`. What remains is in `function.__argN` variables. A result
  is in `a` or `hl`. A routine called from C can modify everything but `sp`.
- A C function and a global variable have their own name as a label, or `user_name`
  when BASM sees something else there: `ch` is a hexadecimal number. A local
  variable is `function.variable`, and a `static` one of a file `file__name`.
- `__asm ... __endasm;` contains BASM lines, copied as they are. In a macro, they
  become a single line: separate the instructions with `:`.

## Firmware, or the whole machine

The firmware runs when `main` starts, unless it is `void main(void) __bare`.

```c
void main(void)
{
    puts("with the firmware");
    __bare_metal {          // interrupts and registers are yours
        effect();
    }                       // and given back
    puts("with it again");
}
```

Calling the firmware where it does not run, even through other functions, is a
compilation error that shows the chain of calls. So is calling a `__bare`
function while it runs. Assembly routines are trusted: declare them `__firmware`
or `__bare` when they need one or the other.

## What goes in the program

Functions, variables, strings and runtime routines that nothing reaches from
`main` or from the assembly are left out, and so is unreachable code, such as
`if (DEBUG) { ... }` when `DEBUG` is 0. Assembly is always kept whole, as the
compiler does not analyse it: any C name it contains counts as used.

## What is computed while compiling

Constant expressions, conditions, and the calls of a C function whose arguments are
known, when it only uses its own variables: `line_address(10)` costs nothing. A call
without result is never removed, as it may be there to wait.

A `__compile_time` function runs while compiling. What it writes in global variables
becomes their initial value, and it is not in the program:

```c
u16 lines[200];
__compile_time void make_lines(void)
{
    for (u8 y = 0; y < 200; y++) {
        lines[y] = 0xC000 + (y / 8) * 80 + (y % 8) * 2048;
    }
}
```

It can call other C functions, but neither assembly nor the firmware. An access outside
of an array, or to a variable that has no value yet, is an error. `--no-opt` disables
the evaluation of ordinary calls, not these functions.

`inline` is accepted, but functions are not inlined yet: use a macro.

## What is not supported

`long`, floating-point numbers, bit-fields, variadic functions, and structures
given, returned or assigned by value (give their address). `int` has 16 bits and
`char` has no sign. Loading and saving files from C comes with the next milestone;
until then, call your assembly routine.

- Local variables have fixed addresses, which is fast on a Z80. Recursion works
  (they are saved around the calls), except when the address of a local variable
  is taken: this is refused. A C function must not be called by an interrupt, nor by
  an assembly routine that it has called, while it is already running: the compiler
  does not see that.
- `const` is not enforced, and `volatile` is ignored: every access written in C is
  done, except a value that is read and not used.
- The compiler stops at the first error.

## Tests

```sh
cargo test -p cpclib-cc                          # run on a simulated Z80
CPCLIB_BEMU=/path/to/bemu cargo test -p cpclib-cc --test examples
CPCC_SEEDS=20 cargo test -p cpclib-cc --test differential   # more random programs
```

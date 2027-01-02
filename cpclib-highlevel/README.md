# C for the Amstrad CPC

`cpcc` compiles C into one BASM source, and BASM builds the snapshot, the disc
or the binary. There is no linker and no change in the syntax of BASM. Assembly
is not hidden: the generated source is always written beside the result, with
the lines of C as comments, and C and assembly use each other's labels.

```sh
cargo run -p cpclib-cc -- main.c other.c -o demo.sna     # or .dsk, .bin, .asm
```

In a `bndbuild` project, it is a task: `cmd: cpcc main.c -o demo.sna`.

The assembly source has the name of the output with `.asm`: a file of yours is never
overwritten, and a disc that exists keeps its other files.

`PLAN.md` explains the design and what comes next. Three complete programs:

- [`cpclib-cc/examples/mixed`](cpclib-cc/examples/mixed): the firmware prints, a
  raster in assembly runs without it, and the firmware prints again.
- [`cpclib-cc/examples/logon`](cpclib-cc/examples/logon): the first demo of Logon System (1988),
  in one file of C, with its original music. `bndbuild` converts the images and builds the disc.
- [`cpclib-cc/examples/wunderbar`](cpclib-cc/examples/wunderbar): a demo of Benediction and Arkos
  (2017). Its bars are drawn in a single line of pixels while the screen shows it, and `halt` starts
  each frame at the same place.

## Assembly

```c
#include_asm "raster.asm"                       // a plain BASM file

extern void set_background(u8 ink __reg(a)) __clobbers(bc) __nops(11);
extern bool load_part(u8 n __reg(a)) __returns(carry);
extern const u8 sprites[];                      // a label
extern void TXT_OUTPUT(u8 c __reg(a)) __at(0xBB5A) __firmware;
```

- `__reg(r)` gives the register of an argument and `__returns(r)` the one of the
  result (`carry` and `zero` are possible). The call is the loading of the
  registers and a `call`: there is no wrapper.
- `__clobbers(r, ...)` says which registers the routine modifies, besides its arguments,
  its result and the flags, which are always supposed to be. The C code may then keep
  its variables in the other ones during the call, so nothing must be forgotten. Without
  `__clobbers`, everything is supposed to be modified.
- `__nops(n)` is verified by BASM, from the label to the local label `.end` the
  routine has to define on its `ret`: the `ret` is not counted.
  This count ignores loops and calls. A routine that has some must have no `.end`: its `__nops` is
  then trusted, so count all the turns.
- Without `__reg`, the first word is in `hl`, the next ones in `de` and `bc`; the
  first byte is in `a`. What remains is in `function.__argN` variables. A result
  is in `a` or `hl`. A routine called from C can modify everything but `sp`.
- A C function and a global variable have their own name as a label, or `user_name`
  when BASM sees something else there: `ch` is a hexadecimal number. A local
  variable is `function.variable`, and a `static` one of a file `file__name`.
- `__asm ... __endasm;` contains BASM lines, copied as they are. In a macro, they
  become a single line: separate the instructions with `:`. The parameters of the macro
  are replaced there, and nothing else is, so do not give them the name of a register:

  ```c
  #define BORDER(ink) __asm ld bc,#7f10 : out (c),c : ld c,ink : out (c),c __endasm
  ```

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

### Debugger and editor

- A snapshot says which line of C each address comes from, so the emulators that read its `SRCL`
  chunk show the C source.
- `cpcc main.c -o main.sna --sourcemap main.map` writes the same for the debugger of cpclib.
  With this name, debugging a `bndbuild` rule that runs `main.sna` shows the C lines without assembling again.
- `cpclib-lsp` shows the errors and the warnings of the C files that a build file gives to
  `cpcc`, with the options of this command. It ignores the other C files.

### Exact timing

```c
disable_interrupts();
wait_vsync();
__exact(19968) for (;;) {                       // each turn lasts one frame
    __exact(64 * 40) { move_sprites(); }        // this block lasts 40 lines
    __exact(64) for (u8 y = 0; y < 200; y++) {  // and each turn of this loop one line
        set_background(y & flash ? GA_BLACK : GA_BRIGHT_WHITE);
    }
}
```

Counting the whole frame is not necessary: `wait_interrupt()` is a `halt`, and what follows it
always starts at the same place. Only what is on the screen has to be exact, and the remainder can
last what it wants:

```c
for (;;) {
    wait_vsync();
    wait_interrupt();                           // two lines after the vertical synchronisation
    disable_interrupts();
    __exact(64 * 70) { move_sprites(); }
    __exact(64) for (u8 y = 0; y < 100; y++) set_background(colours[y]);
    enable_interrupts();
    play_music();                               // no need to be exact
}
```

- `__exact(n) { }` lasts exactly `n` nops, whatever the path. Before a loop, `__exact(n)`
  is the duration of **each turn**, with the test and the jump. The first test, when it
  is done before the first turn, is not counted.
- The compiler measures its own instructions, makes the two sides of each condition last the
  same, and waits for what remains: at the end of a block, and at the beginning of a turn.
- What remains of a turn is waited at its beginning. To move an effect on the screen, change
  the duration of what follows it in the turn.
- `memcpy` is an `ldir` when its size is known, and can be measured.
- `__wait(n);` waits `n` nops. Use it to move something inside a block or a line.
- `__nops(n)` after the parameters of a C function gives it a duration, without its `ret`
  (`u8 next(u8 x) __nops(40) { ... }`). It is not inlined.
- What is too long is an error that says by how much. So is what cannot be measured: a loop whose
  number of turns is not known, multiplications and divisions that need a routine, calls by
  pointer, and the assembly routines without `__nops`. The `__asm` blocks are measured when they have
  neither loop nor `call`.
- The C functions that exact parts call are measured too, and made regular when their
  paths differ. They are then as slow as their longest path, everywhere they are called.
- An interrupt takes its time anywhere: disable them, or count what they take.
- `return`, `goto` or `break` cannot leave a block. They can leave or restart a loop
  whose turns are exact: `continue` and `break` of this loop wait for the end of the turn.

### Colours, screen and sound

`<cpc/hardware.h>` has what a demo needs without the firmware: `set_ink`, `set_background`,
`set_mode`, `write_crtc` and `write_psg`. They always last the same, so they can be used in
`__exact`. The colours are named as the Gate Array knows them, `GA_BLACK` to `GA_BRIGHT_WHITE`,
which is also what `img2cpc` writes in its palettes.

`gate_array(value)` sends one byte to the Gate Array, in 6 nops and without a call: select a pen
once, then change its colour as often as needed.

`mode0_pixels(left, right)` is the byte of two pixels in mode 0. `screen_address(x, y)` is the
place of a byte of the screen, and `SCREEN_WIDTH`, `ROW_HEIGHT` and `NEXT_LINE` are what it is
computed from. `fast_copy` is a `memcpy` that takes 5 nops for each byte instead of 6, and 2 bytes
of program.

### Interrupts

```c
#include <cpc/hardware.h>

__interrupt void tick(void) { ticks++; }        // saves AF, BC, DE and HL

__bare_metal {
    set_interrupt(tick);                        // 300 times per second
    effect();
}                                               // the firmware has its own again
```

IX and IY are also saved when the function runs some assembly, multiplies or divides
`long` numbers, or has something exact (`__exact`, `__wait`). The other registers
(`AF'`, `BC'`, `DE'`, `HL'`) never are: C does not use them, your assembly may. As
variables are static, a function used both by an interrupt and by the rest of the
program is refused, when it has variables or calls by pointer something that receives
an argument in `hl`. What an assembly file calls by itself during
an interrupt is not seen.

## Files

```c
#include <cpc/files.h>

u16 size = load_file("LEVEL1.BIN", buffer);     // 0 when it is not possible
bool done = save_file("SCORES.DAT", scores, sizeof scores);
```

AMSDOS does it, so the firmware has to be there; it is initialised again when `RUN"` has
removed it. A file to load needs its AMSDOS header, which gives its size: the files made
by BASM have one.

With `-D OWN_LOADER`, the same two functions are yours, in C or in assembly, and can be
called without the firmware. The build fails if you have not written one that is used.
[`fdctools`](cpclib-cc/fdctools) has one, over the FDC Tools of Targhan/Arkos: the program
does not change, only its build.

```sh
cpcc game.c -o game.dsk                                     # with AMSDOS
cpcc -D OWN_LOADER game.c fdctools/loader.c -o game.dsk     # without it
```

A file can also be in the program. `#embed` writes its bytes as numbers:

```c
static const u8 logo[] = {
#embed "logo.bin"
};
```

With `bndbuild`, `logo.bin` is made from an image by `img2cpc`, which also writes the palette.

## Extended memory, alignment

```c
__align(256) static u8 sinus[256];

__bank(0xC4) static const u8 map[8192] = {...};
__bank(0xC4) void draw_map(u8 x) { ... map[i] ... }
```

What is in a `__bank` (`0xC4` to `0xC7` on a 6128) is at `0x4000`-`0x7FFF` when this bank
is connected. Calling a function connects its bank, and puts the previous one back:
`draw_map(3)` can be called from anywhere. To use the variables of a bank from a function
that is not in it, connect the bank with `set_bank(0xC4)`, and give back the value it
returns when you have finished.

The rest of the program must not be in `0x4000`-`0x7FFF`: compile with `--org 0x8000`, or
let it end before `0x4000`; BASM verifies it. A snapshot contains the banks. On a disc,
they are files beside the program (`GAME.C4`) that it loads when it starts. Local variables
and strings always stay in the central memory.

## What goes in the program

Functions, variables, strings and runtime routines that nothing reaches from
`main` or from the assembly are left out, and so is unreachable code, such as
`if (DEBUG) { ... }` when `DEBUG` is 0. Assembly is always kept whole, as the
compiler does not analyse it: any C name it contains counts as used.

## What is computed while compiling

```c
constexpr u8 WIDTH = 80;                        // a number: it is not in memory, unlike a `const`
constexpr u8 rows[] = {0, 8, 16};               // as `static const`
constexpr u16 line(u8 y) { return 0xC000 + y / 8 * WIDTH + y % 8 * 0x800; }
constexpr u16 TEXT = line(86);
static_assert(line(8) == 0xC050, "one row below");
```

`constexpr` numbers and arrays are those of C23, and `rows[1]` is a constant too. On a function, which C23 does not have, it is the
same as `static`, and says that it is there to be computed: the value of a `constexpr`, of a global
variable, the size of an array... can be the result of any C function that only depends on its
arguments.

Everywhere else, constant expressions, conditions, and the calls of a C function whose arguments are
known, when it only uses its own variables: `line_address(10)` costs nothing. A call
without result is never removed, as it may be there to wait.

A `__compile_time` function runs while compiling. What it writes in global variables, even
`const`, becomes their initial value, and it is not in the program:

```c
static const u16 lines[200];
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

## Integers

`char` has 8 bits, `short` and `int` 16, `long` 32. `<cpc/types.h>` names them `u8`,
`i16`, `u32`... and `<stdint.h>` `uint8_t`, `int16_t`, `uint32_t`...

Everything is computed with 8 bits when this gives the same result, else with 16, else
with 32. A `long` takes two pairs of registers out of three, and is often in memory: use
it where you need it. Some rules of C are easy to forget:

- `a * b` of two `u16` has 16 bits, even when it goes in a `long`: write `(u32)a * b`.
- A decimal number from 32768 is a `long`: in `x / 40000`, the division has 32 bits. Write
  `40000u` to have 16 bits without a sign. A hexadecimal one, as `0xC000`, is `unsigned`.

- `89 * 4096` is computed with 16 bits, even when it goes in a `long`: write `89L * 4096`. There
  is a warning when the numbers are known.

From assembly, a `long` is in DE (high word) and HL (low word), with `__reg(dehl)` and
`__returns(dehl)`. The first `long` argument is there when HL and DE are free. Another
one is in the variable of the parameter, so a function that has two cannot be called by
address. Multiplying or dividing them modifies IX. Otherwise, C only
touches IX and IY in the functions that have something exact, to keep more variables in registers.

## Registers and inlining

The local variables are in registers when there is one that is free, and the others in
memory. The code is at its best when a loop has few variables.

- Small functions, and those called once if they are not too big, are copied where they
  are called. `inline` asks it for a bigger one. Recursive functions and those with
  `__asm` never are, nor those with loops or conditions when the call itself depends on
  a condition inside an expression, as in `a && f(b)`.
- A variable that your assembly names (`draw.x`) stays in memory, and its function is
  not copied.
- Global variables, arrays and what pointers give are always read and written in memory,
  where the source does it. `volatile` also keeps a local variable in memory, and the
  reads whose result is not used.
- `--no-opt` disables all of it, to compare.

## What is not supported

Floating-point numbers, `long long`, bit-fields, variadic functions, and structures
given to a function or returned by value (give their address). `char` has no sign.

- Local variables have fixed addresses, which is fast on a Z80. Recursion works
  (they are saved around the calls), except when the address of a local variable
  is taken: this is refused. A C function must not be called by an assembly routine
  that it has called, while it is already running: the compiler does not see that.
- The compiler stops at the first error. It warns of a constant that is too big for the
  byte that receives it or is compared with it, and of a function that may end without its
  `return`.

## Tests

```sh
cargo test -p cpclib-cc                          # run on a simulated Z80
CPCLIB_BEMU=/path/to/bemu cargo test -p cpclib-cc --test examples --test machine
CPCC_SEEDS=20 cargo test -p cpclib-cc --test differential   # more random programs
```

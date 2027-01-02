# cpclib-highlevel: plan

High-level languages for the Amstrad CPC, starting with C. C is compiled to
readable BASM source, and BASM builds the program (SNA, DSK, binary).

Assembly stays first class: a hand-written `.asm` file is included as it is, and
calling it from C costs nothing more than loading its registers.

## 1. Principles

1. **BASM is the back end.** There is no linker, no object format and no new BASM
   syntax. Whatever a linker would do is done by the compiler or by BASM.
2. **Whole program.** All the C files are compiled together into one `.asm`.
3. **The output is meant to be read**: C names are kept, the C line is given as a
   comment, and the file can be taken over by hand.
4. **Never silently wrong.** What is not supported is an error at its C line.
5. **Who owns the machine is checked.** Firmware and bare-metal code can live in
   the same program, and mixing them up is a compile error.
6. **Reuse cpclib** before writing anything.

## 2. Pipeline and crates

```
 .c/.h ─► preprocessor ─► parser + types ─► IR ─► Z80 ─► optimiser ─► .asm ─► BASM ─► .sna/.dsk/.bin
          cpclib-c-preproc cpclib-c-front  └ cpclib-c-codegen ┘        ▲
          └──────────────────── cpclib-cc (driver, runtime, headers) ──┘
                                                           your .asm files
```

| Crate (in `cpclib-highlevel/`) | Role | Knows about |
|---|---|---|
| `cpclib-c-preproc` | Phases 1 to 4 of C: tokens, `#include`, macros, conditions | C tokens only |
| `cpclib-c-front` | Parser, types, constant evaluation, checks. Produces the IR | C, and the CPC attributes |
| `cpclib-c-codegen` | IR to BASM source, calling convention | Z80 and BASM |
| `cpclib-cc` | The `cpcc` command and its library, runtime, system headers | Everything |

The IR (typed trees in a flat list of statements and labels) is the border between
the front end and the code generator: another language could produce it.

### What is reused

| Need | Crate |
|---|---|
| Assembling, `INCLUDE`, `ASSERT`, `countnops`, SNA/DSK output | `cpclib-basm`, `cpclib-asm` |
| Booted 6128 snapshot, firmware addresses | `inner://cpc6128.sna`, `inner://firmware/*.asm` |
| Durations of `__asm` | `cpclib-z80flow` |
| Names BASM reserves | asked to the BASM parser itself |
| Error display | `codespan-reporting`, already used by BASM |
| Whole-machine tests | bemu (`$CPCLIB_BEMU`, as `cpclib-dap` does) |

`cpclib-z80emu` only executes a few opcodes, so the unit tests use a small Z80
emulator, as a dev-dependency.

## 3. Preprocessing ("précompilation")

It is a crate of its own, usable alone (`cpcc -E`).

* `#include "x"` / `<x>`, `-I`, `#pragma once`
* `#define` of objects and functions, `#`, `##`, variadic macros, `#undef`, `-D`
* `#if`, `#ifdef`, `#ifndef`, `#elif`, `#else`, `#endif`, `defined`
* `#error`, `#warning`, `#line`, `__FILE__`, `__LINE__`, `__CPC__`
* every token remembers its file and line, so errors are shown in your file, not
  in the expanded text

Additions for assembly:

* `#include_asm "raster.asm"` includes a BASM file in the program, without the
  C preprocessor reading it
* `__asm ... __endasm;` is kept verbatim: `#4000` and `;` mean what they mean in BASM

Two neighbours of preprocessing:

* **Compile-time evaluation**: constant expressions are folded, calls with known
  arguments are replaced by their result, and `__compile_time` functions fill tables
  (all in M1, by interpreting the IR).
  BASM's own `REPEAT`, `sin()` and so on are available from assembly.
* **Precompiled headers / objects**: not planned. Whole-program compilation is what
  allows static locals, and a CPC program is small.

## 4. The C that is accepted

`char` is 8 bits and **unsigned**, `short`, `int` and pointers are 16 bits, `long` is
32 bits.

| | M1 | Later |
|---|---|---|
| Types | 8/16-bit integers, `_Bool`, pointers, arrays, structs, unions, enums, typedef, function pointers | `long` (M3b, done), bit-fields |
| Statements | all, `switch` and `goto` included | |
| Expressions | all on those types | struct assignment (M2) |
| Initialisers | scalars, arrays, structs, strings, designated | |
| Functions | fixed arguments, recursion | variadic |
| Never | `float`, `double`, `long long`, VLAs | |

## 5. Calling convention

Locals and parameters are **static**: `ld a,(f.x)` is smaller and faster than
`(ix+d)`. A function that may be recursive has its variables saved around the
recursive calls; taking the address of a local there is an error.

Arguments go in registers, in order: 16 bits in the first free of HL, DE, BC; 8 bits
in the first free of A, C, B, E, D, L, H; 32 bits in DEHL when both pairs are free. What
does not fit is stored in the parameter's variable. Results are in A, HL or DEHL.
Everything else may be modified, except IY and the alternate registers, which the
compiler does not touch. IX is only used by the 32-bit multiplication and division
routines: an interrupt handler that may reach one saves it.

A declaration can say otherwise, which is how assembly is called:

```c
extern void raster_line(u8 ink __reg(a)) __clobbers(bc) __nops(11);
#include_asm "raster.asm"
```

* `__reg(r)` the register of an argument
* `__returns(r)` the register, or the flag (`carry`, `zero`), of the result
* `__clobbers(...)` what is modified (the other registers may hold variables during the call)
* `__nops(n)` checked by BASM from the label to the label's `.end`, which is on the `ret`
* `__at(address)` something that is already in memory: a ROM routine, a hardware
  table

From assembly, C names are themselves: `counter`, `draw`, `draw.x` for a local,
`file__name` for a `static`. A name BASM reserves (`a`, `next`, `print`...) gets the
prefix `user_`.

## 6. Who owns the machine

| | Firmware | Bare metal |
|---|---|---|
| Interrupt (&0038) | the firmware's | `ei : ret`, or yours |
| `AF'`, `BC'` | reserved | free |
| Lower/upper RAM | protected | protected if you come back |

```c
void main(void) {              // starts with the firmware
    puts("loading");
    __bare_metal { effect(); } // saved, taken over, given back
    puts("done");
}
```

* A function marked `__firmware`, **and any function that calls one**, cannot be
  called in `__bare_metal`. The error shows the chain of calls.
* A function marked `__bare` can only be called from bare metal.
* `void main(void) __bare` never has the firmware: no state to save.
* Taking over saves &0038-&003A, `AF'` and `BC'`. Giving back restores them and sends
  `BC'` (mode and ROMs) to the Gate Array. The CRTC is left as it is.
* Jumping out of a `__bare_metal` block (`return`, `goto`, outer `break`) is an
  error.

Loading and saving are two functions, `load_file` and `save_file`, given by AMSDOS or,
with `-D OWN_LOADER`, by your own loader. A missing one is a build error. A program started by `RUN"` also
has to initialise AMSDOS again (`KL_INIT_BACK`).

## 7. Code generation

Unreachable code is removed, then the functions, data and runtime routines that
neither `main` nor the assembly can reach (M1).

M1: each expression is evaluated in HL or A, with DE or C as the second operand;
constants and variables are used in place. What makes it decent:

* **narrowing**: C computes `u8 + u8` on 16 bits; when only 8 bits are used, 8 are
  computed
* multiplications by constants become shifts and additions
* comparisons jump directly
* only the runtime routines that are used are emitted

M3: the small functions are copied where they are called, on the IR. Then an optimiser
works on the instructions of each function, as a typed list (`machine.rs`,
`optimise.rs`) that is only made text at the end:

* a variable used for unrelated things becomes several ones
* the variables, and what is pushed for a while, go to the registers that are free, the
  most used in the loops first. What each function really modifies is known, as its
  callees are written first
* the loads of what is already there, and what computes something nobody needs, are
  removed, and short sequences are rewritten

Only the local variables that nothing else can see are concerned. `cpclib-basmopt` was
used before: each pass had to assemble the source again, which took most of the time,
and it only gained 1.5 % more after this one. The `noopt` marks that protect your
assembly from it are still written, so it can be run by hand on the `.asm`.

M4: `timing.rs` comes last, when nothing else changes the instructions. It follows them from
the beginning to the end of each timed part, with the values that are known, so the loops that count from
a constant are really counted. When a condition is not known, it follows both sides up to where
they always meet, and the shortest one waits. `cpclib-z80flow::balance_branches` was the first idea, but it
refuses loops. In a function that has timed parts, the conditional jumps are always `jp`: 3 nops
in both cases.

## 8. Tests

1. Unit tests in each crate.
2. **Execution**: C is compiled, assembled by BASM, run by a Z80 emulator, and the
   result compared with the expected one, with and without the optimiser.
3. **Differential**: random expressions are compared with a reference evaluator
   in Rust.
4. **Rejection**: each unsupported or forbidden construct gives its error.
5. **Whole machine**: bemu runs the snapshot, and the memory and screen are checked.
   Skipped, and said so, without `$CPCLIB_BEMU`.

## 9. Milestones

* **M1, mixed program** (done): print with the firmware, run a hand-written
  raster, come back, print again. The four crates, the `cpcc` command, SNA and DSK.
* **M2, files and demo needs** (done): load/save hooks with AMSDOS, `bndbuild` task, `__bank`
  and `__align`, interrupt handlers in C, struct assignment.
* **M3, speed** (done): register allocation, inlining, `volatile`, use of `__clobbers`.
* **M3b, `long`** (done): 32-bit integers, computed on fewer bits when the result is the same.
* **M4, timing** (done): `__exact(64) { }` blocks and loops, equal branches, `__wait`, and
  `__nops` for the C functions.
* **M5, comfort** (done): the lines of C in the debugger and in the snapshots, the errors in the
  editor.

## 10. Risks

| Risk | Answer |
|---|---|
| Slow code for the inner loops | They are written in assembly; M3 |
| The optimiser breaks the code | Execution tests with and without it, `--no-opt` |
| Static locals and interrupts | A function used by both an interrupt and the main program is refused |
| The firmware after bare metal | bemu test; the CRTC and the inks are documented as yours to restore |

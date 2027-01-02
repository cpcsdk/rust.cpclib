# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- `cpcc` `constexpr`, `bool`, `true`, `false` and `static_assert` are known without a header. A `constexpr` number is in no memory, and a constant may be the result of a function
- `cpcc` `<cpc/hardware.h>` names the colours of the Gate Array (`GA_RED`) and the layout of the screen; `fast_copy` copies with an `ldi` for each byte
- `cpcc` `#embed`, the Gate Array, the CRTC and the sound chip in `<cpc/hardware.h>`, `memcpy` in `__exact`, a warning when constants overflow
- `cpcc` example: the first demo of Logon System, written again in C, with its original music
- `cpcc` example: Wunderbar, the 4K demo of Benediction and Arkos, written again in C
- `cpcc` `gate_array` and `mode0_pixels` in `<cpc/hardware.h>`, and more functions of the firmware in `<cpc/firmware.h>`
- `cpcc` the code of `__exact` is faster: variables in the halves of IX and IY, tables of 256 bytes that are aligned, pointers that move while they are used
- `cpcc` the lines of C are in the snapshots and, with `--sourcemap`, in the debugger
- `cpclib-lsp` the errors and the warnings of the C files that a build file gives to `cpcc`
- `cpclib-lsp` the symbols of the workspace (`workspace/symbol`), under the full names `basm` exports. The server announced them and answered "Method not found"

### Fixed
- `cpcc` a function called before or after an exact part, but not in it, is no longer as slow as its longest path
- `cpcc` `const` is enforced: writing to what is `const` is an error, and losing it in a conversion a warning
- `cpcc` the snapshot of a program under `0x4000` (`--org 0x1000`) starts: the lower ROM was in its place
- `cpcc` a hand-written routine with a loop or a call can no longer have a wrong `__nops`: with `.end` it is refused, without it is trusted
- `basm` `crunch` a file is no longer taken for one with an AMSDOS header when only its length agrees: the checksum is verified too. A source could be refused by chance, and 128 null bytes included with `INCBIN` disappeared
- `cpclib-lsp` the definition of a full name (`draw.loop`, `gfx.pen`, `gfx.pen.wait`) and of a label made by a macro is found, also in a file included from a `MODULE`
- `cpclib-lsp` the definition of a local label is the one of its own global label, and no longer the first of the file with the same name
- `cpclib-asm` `cpclib-lsp` a source with `ASMCONTROL PRINT_PARSE` no longer makes the server panic
- `cpclib-amstrad-database` CPCRulez gives its files again: the pages of the RulezCharge ROM are asked first, in plain HTTP as a CPC does (the download address of `DSKapi.php` is a 404), and a game of several discs or sides has a link for each

## [0.15.1] - 2027-01-01

### Added
- `cpclib-amstrad-database` the CPC archive of NVG (<https://ftp.nvg.ntnu.no/pub/cpc/>) is a catalogue (`nvg::Nvg`): searched by title, publisher, author, type and language, with the pictures of CPC Power, without a key nor a captcha

## [0.15.0] - 2026-12-31

### Changed
- `basm`, `bndbuild`, `img2cpc`, `cpc2img`, `cprcli`, `xfer`, `dsk_manager`, `hideur` their command lines are typed structures (`BasmArgs`, `BndBuildArgs`, `Img2CpcArgs`...), as those of the other tools. Their options are the same, but their libraries take these structures instead of clap's `ArgMatches`, and `cpclib_bndbuild::process` and `process_with_observer` replace `process_matches` and `process_matches_with_observer`
- Every number given to these tools is read by the parser of `cpclib-common`: `0x10`, `&10`, `#10` or `16`

### Fixed
- `img2cpc` `scr --compress` and `m4 --watch` are flags: they wanted a value
- `img2cpc` `exec` panicked, and `--mask-color 0` and `--replacement-color 0` were not the ink 0
- `img2cpc` `sprite --code` wrote nothing without `--mask`, and says that it wants `--r1 32` instead of a panic
- `img2cpc` no longer prints traces for debug
- `bndbuild` `--add` panicked without `--kind`, and `--graphviz`, the other name of `--dot`, could not be typed
- `dsk_manager` `put` panicked without `-z`, `xfer` `-x` without a file, `cpc2img` without a command, and `cprcli` on a file that is not a cartridge

## [0.14.0] - 2026-12-31

### Added
- `cpclib-cro`, `cpclib-crocli` add these crates: CRO files, the containers of ROMs of <https://github.com/Logon-System/CRO-Format> (groups of cartridge pages, or of firmware, upper and Multiface ROMs). The library reads and writes them, converts them from and to CPR (`Cro::from_cprs` makes one of a list of cartridges with their labels), and lays their groups out in the memory of a board; `crocli` makes, shows, changes and takes them apart, and is the `cro` command of `bndbuild`

### Changed
- `cpclib-crunchers`, `crunch`, `basm` the LZ4 cruncher is a new one, in Rust: it looks for the cheapest way through all the matches, makes the same raw blocks for the same decruncher, never larger than before, and exists on wasm too

### Fixed
- `cpclib-crunchers`, `crunch` LZ4 crunched to nothing, without an error, what takes more than 64 KB once crunched

## [0.13.2] - 2026-12-30

### Changed
- The image tools read and write PNG (APNG included), GIF, JPEG and BMP only: the other formats of the `image` crate are no longer built, its AVIF encoder among them, which weighed several MB in every program that handles a picture

## [0.13.1] - 2026-12-29

(The tag `v0.13.0` was never published.)

### Added
- `cpclib-parados` add this crate: the layouts of ParaDOS's two formats of 10 sectors (`&91` and `&81`), with which the AMSDOS managers read and write such discs
- `cpclib-amsdos` add this crate: what `cpclib-disc` had of AMSDOS (the catalogue, the files, their headers, and the `dsk_manager` and `hideur` programs)

### Changed
- `cpclib-disc` keeps the images of discs only: AMSDOS is in `cpclib-amsdos`, whose managers are given the layout of the disc

## [0.12.2] - 2026-12-29

### Changed
- `basm` `(IX)` and `(IY)` without a displacement are fake instructions in every instruction but `JP`: they are assembled as `(IX+0)` and `(IY+0)`, with the warning of the fake instructions (the `fake-instruction` category, which can be disabled)

### Fixed
- `basm` `LD r,(IX)` and `LD r,(IY)` (for `B`, `C`, `D`, `E`, `H` and `L`), `LD (IX),n` and `LD (IY),n` are assembled as `(IX+0)` and `(IY+0)`: the byte of the displacement was missing, and the Z80 took the next one for it. `JP (IX)` does not change

## [0.12.1] - 2026-12-26

### Added
- `basm` every encoding of `BIT n,(IX+d)` and `BIT n,(IY+d)` can be written: the register that `RES` and `SET` take as a third operand is accepted for `BIT` too, where it only selects the encoding (`bit 0,(ix+5),b` gives `DD CB 05 40`). Without it the documented encoding is made, as before (#176)

### Fixed
- `basm` a relative jump too far (`JR`, `DJNZ`) is an error even when every symbol is known at the first pass: it was assembled silently with a displacement of 0 (#177, #179)
- `basm` `JR` refuses the conditions it does not have (`PO`, `PE`, `P`, `M`), when the source is read and when it is assembled: `jr po, label` was assembled as `JR NZ`. `JQ` is a `JP` for them (#181)
- `basm` an `INCLUDE` whose file name holds a variable not known yet no longer blocks basm for ever, about one run in ten, when a listing is asked from a program built with the parallel features (#182)
- `basm` the register given as a third operand to `RES` and `SET` is read only after `(IX+d)` or `(IY+d)`: `res 1,(hl),c` and `res 1,b,c` were accepted and the register ignored, they are syntax errors (#176)
- `cpclib-tokens` (the opcode tables the disassemblers read) the eight encodings of `BIT n,(IX+d)` and `BIT n,(IY+d)` are told apart when disassembled, so that the listing assembles back into the same bytes (#178)
- `cpclib-z80flow` the third operand of `BIT` is not taken as a register that is written (#178)
- `cpclib-runner`, `cpclib-bndbuild` install TuxAPE again: its site only keeps the current version, which is now asked to the site
- `cpclib-runner`, `cpclib-bndbuild` install 2cdt again: on Linux and macOS from its sources of 2020, on Windows from the archive of July 2010, the last one with a Windows program

## [0.12.0] - 2026-12-25

### Added
- `basm` the snapshots it makes say the source line of each address, for an emulator to show the source of what it runs: the `SRCL` chunk (format: `RawSourceMap::snapshot_chunk`), packed with LZ4 when that makes it shorter; `--nochunk SRCL` leaves it out
- `basm` the `SIDE` argument of `SAVE "file", start, size, DSK, "disc.dsk", SIDE` selects the side of a double sided disc (0 or 1; it was parsed and ignored), and the `--double-sided-disc` option makes the discs built by `SAVE` double sided
- `cpclib-disc`, `dskmanager` double sided discs made of two AMSDOS sides: the `data-ds` and `data42-ds` formats, the `--side` option of `catalog`, `get` and `add`
- `cpclib-chunks` add this crate: the debug information emulators read - REMU, ACE (`BRKC`, `SYMB`) and WinAPE (`BRKS`) chunks, WABP breakpoints - moved out of `cpclib-sna` (which re-exports them). `cpclib-cpr` uses it for its REMU chunk instead of depending on `cpclib-sna`
- `basm` add the `div` integer division operator, the `sizeof(structure)` function and the `FOR var = a TO|UNTIL b [STEP s]` syntax (ideas from the fantams assembler, see #107)
- `basm` add the `RELOCATE_START`, `RELOCATE_END` and `RELOCATE_TABLE` directives (#73)
- `basm` add the `countnops(label1, label2)` function (#74)
- `cpclib-bndbuild` add the `zik2cpc` command line tool and bndbuild command (#119)
- GitHub Actions CI/CD workflows for automated testing and quality checks
- CONTRIBUTING.md with development guidelines and setup instructions
- Workspace-level version management for consistency across crates
- Add all executbles in the documentation. They are AI generated. So they may not be perfect, but they should be a good starting point for documentation.
- `cpclib-catart`add this crate to handle catalog art
- `cpclib-csl`add support for CSL file parsing and generation (mainly to check validity of existing ones)
- `cpclib-basic` add support for binary encoded programs (tokenized BASIC)
- `cpclib-basmdoc` add a new crate to handle documetnation of z80 projects
- `cpclib-bndbuild` add support fof Z80Profiler by Targhan/Arkos
- `cpclib-bndbuild` add support of the catalog command
- `cpclib-bndbuild`, `cpclib-runner` add the CPCSyntaxError (`cpcse`) and konCePCja (`koncepcja`) emulators
- `cpclib-bndbuild`, `cpclib-runner` add the TuxAPE (`tuxape`) emulator, installed from a GitHub release
- `cpclib-bndbuild`, `cpclib-runner` add the fantams assembler, built from its sources on first use
- `cpclib-bndbuild`, `cpclib-runner` download the bemu emulator from the releases of github.com/rgiot/bemu instead of building it from its sources
- `cpclib-dap`, `cpclib-vscode` memory elsewhere than the CPU's paging: a view (`-mv`, `-dv`, `-sv`) reads through a chosen paging (the RAM configuration and page, the lower and upper ROMs, an upper ROM's number, a CPC+'s cartridge page and ASIC registers, what a write reaches), and shows a RAM bank, a ROM or a cartridge page by its location (`UPPER07:0000`, `B04:0000`, `CART01:0000`) where it runs; the panels have a paging form, the disassembly view a picker for them
- `cpclib-dap` with bemu: a Continue in a BASIC program no longer skips a breakpoint's pass on a loaded machine (bemu's BASIC step answers before it is done: the state was read while it still ran)
- `cpclib-dap` with bemu: a headless launch passes `--console` to a bemu that has it (its window became the default: without a display it did not start)
- `cpclib-dap` with bemu: a memory or I/O breakpoint's stop names the instruction that made the access and its source line (the program stops after it, as with ACE)
- CI: the bemu end-to-end tests run against bemu's latest release (native and web build), and the VS Code extension's tests run with its build
- `cpclib-basm` add `--no-brk-labels` (`AssemblingOptionFlags::BrkLabels`): labels named `BRK...` are then not breakpoints
- `cpclib-basm` as in rasm, a label named `BRK...` (or `@BRK...`, or a local `.BRK...`) is a breakpoint on its address, in the snapshot chunks and for the debugger, which names it after the label
- `cpclib-basm` a `BREAKPOINT` may name a label defined further on (`breakpoint later` used to crash basm, `ADDR=later` to fail); the directive's arguments are documented
- `cpclib-dap` with bemu, a `BREAKPOINT` directive's red dot is the directive: matched by the line it is written on (a memory or port directive was taken for a breakpoint on the next instruction, and a directive's condition was overridden by its dot); clearing the dot takes it back, its condition, hit count or log message replace the directive's; `STEP=N` is applied: it acts from its N-th match on, as the breakpoint manager's step (which let N pass before) and a hit count N
- `cpclib-lsp` clearing the red dot of a `BREAKPOINT` directive with arguments comments it out (it was left half-written, not assembling), and setting the dot again brings it back; a red dot's condition is written as the directive's `CONDITION="..."`; rasm's single-quoted arguments are read
- `cpclib-dap` debug bemu in a VS Code tab by default: its web build (downloaded from bemu's releases, or `$CPCLIB_BEMU_WEB`) is served over loopback and the adapter relays bemu's debug API to the page; `"bemuWindow": true` starts the native bemu bndbuild installs, in its own window
- `cpclib-runner` add `web::bemu`: bemu's web build installed from its releases, and the loopback server relaying its debug API to the page
- `cpclib-bemu-api` add this crate: the types of bemu's debug API (requests, replies, JSON schemas), shared by bemu (the server) and `cpclib-dap` (a client)
- `cpclib-dap` with bemu: every register can be set from the Registers view, memory writes follow the current banking, a raster breakpoint's stop is told with its name, and a request the emulator refuses is reported
- `cpclib-bndbuild` add the `asm` command: one command line for basm, fantams, rasm, sjasmplus, uz80 and vasm. `assemble` is now an alias of `asm`, no longer of `basm`
- `cpclib-bndbuild` add support to the hxcfe (inner) command
- `cpclib-bndbuild` add support to the csl command
- `cpclib-bndbuild` add `archive` command for creating, listing, and extracting .zip and .tar.gz archives
- `cpclib-emucontrol` add support to activate roms (it was only possible to dectivate them before)
- `cpclib-locomotive` new crate to handle the executable for basisc manipulation
- `cpclib-orgams-ascii` add support to ORGAMS files. This crate aims at converting orgams sourceode to ascii and ascii source code to orgams. (in fact utf8, but...)
- `cpclib-basm` add `//` integer-division operator to expressions - always returns an integer, unlike `/` which promotes int/int division to a real value
- `cpclib-basm` add a warning whenever a real (float) value is truncated to an integer anywhere it's used (register loads, memory writes, `list_set`/`string_format`, `.sym` export, bitwise/shift operators, comparisons, ...), since this almost always indicates an unintended `/` where `//` was meant. The warning is typed (`ExprWarning`/`ExprWarningKind`, room for more kinds later) and, inside a single expression with nested sub-expressions, located at the innermost one that produced it rather than just "somewhere in this statement". Never fires for a float that exactly encodes an integer (e.g. `6.0 / 2`)
- `cpclib-basm` the pre-existing "value does not fit" overflow warning (register/memory immediates) now uses the same typed warning mechanism as the new real-value-truncation warning, instead of being categorized by matching a substring in its rendered text

### Changed
- Standardized README filename from `.mkd` to `.md`
- Improved workspace dependency management
- `cpclib-basic` better support of string programs
- `cpclib-bndbuild` add support to catalog, locomotive, csl, basmdoc
- `cpclib-catalog` add catalog visualization and catart creation
- `cpclib-basm` add reorganize the source cdode of the parser
- `cpclib-emucontrol` add support of CSL for controling emulators (partially possible for those without CSL support)
- `cpclib-basm` **BREAKING**: `//` is no longer a line-comment marker (only `;` is now) - `//` is exclusively the new integer-division operator

### Fixed
- `cpclib-runner` a tool downloaded from GitHub was no longer found once ten later versions of it were released (konCePCja): the next pages of its releases are read too
- `basm` a label moved in a later pass (after an `IF` testing a symbol defined after it) did not ask for one more pass: the code before it kept the label's old value (`jp 3` for a label at 4). And in a cartridge (`--cpr`), the pages kept the delayed commands of every pass: an `ASSERT` failed in an early pass failed the build, each `PRINT` was repeated
- `cpclib-disc` a double sided disc was built with all the tracks of its first side before those of the second one, instead of alternating them: once saved, it was not read back as it was written
- `cpclib-disc` (`hfe` feature) anything written to the second side of a double sided DSK whose sectors have the head 0 in their ID went to the first side: such a DSK is no more handled with hxcfe
- `cpclib-bndbuild` AT3 version detection and download URLs
- `cpclib-basm` fix various bugs 
- `cpclib-catalog` fix various bugs
- `HFE` files can be manipulated also from the windows platform (we had issues with the  `hxcfe` dependency before)
- `cpclib-basm` `%` (modulo) no longer panics on a zero divisor, and now truncates toward zero for negative operands (matching `//`) instead of an unexplained integer-wraparound formula
- `cpclib-basm` `matrix_new`/matrix-from-list no longer panics on an empty list, non-list rows, or ragged (differently-sized) rows - reports a clear error instead
- `cpclib-basm` `&&`/`||` in expressions now actually short-circuit - the right operand is no longer evaluated (and can no longer raise a spurious error) once the left side has already decided the result
- `cpclib-basm` expression resolution is faster: ordinary label references (the common case) skip several needless heap allocations they previously paid on every lookup, on every assembly pass

## [0.11.0] - 2025-12-15

### Added
- Multiple successful demo releases using the toolchain:
  - Blight (2025)
  - Amstrology (2025)
  - 4deKades (2025)
  - J'AI PÉ-TÉLÉCRAN (2024)
  - Come Join Us (2024)

### Notable Features
- Z80 assembler with auto-generated code support
- SNA file manipulation with chunk support
- Image conversion to CPC formats
- DSK manipulation (format and add files)
- cpcwifi communication (reset and run file)
- BASIC token generation from source

## Earlier Versions

See git history for detailed changes in earlier versions.

---

## Version Notes

- **0.10.0**: Most crates stabilized at this version
- **0.8.0**: Build tools (bndbuild, runner, cpr)
- **0.5.0**: WASM bindings
- **0.1.0**: Initial releases for newer crates

[Unreleased]: https://github.com/cpcsdk/rust.cpclib/compare/v0.15.1...HEAD
[0.15.1]: https://github.com/cpcsdk/rust.cpclib/compare/v0.15.0...v0.15.1
[0.15.0]: https://github.com/cpcsdk/rust.cpclib/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/cpcsdk/rust.cpclib/compare/v0.13.2...v0.14.0
[0.12.0]: https://github.com/cpcsdk/rust.cpclib/releases/tag/v0.12.0

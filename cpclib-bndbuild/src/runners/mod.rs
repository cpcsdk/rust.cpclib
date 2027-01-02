use cpclib_runner::runner::{Runner, RunnerWithClap};

// Macros for generating runner boilerplate
#[macro_use]
pub mod macros;

pub mod archive;
pub mod asm;
pub mod asmfmt;
pub mod assembler;
pub mod ay;
pub mod basmdoc;
pub mod basmopt;
pub mod bndbuild;
pub mod cpcc;

#[cfg(feature = "tape")]
pub mod cdt;
pub mod cpc2img;
pub mod cprcli;
pub mod crocli;
pub mod crunch;
pub mod csl;
pub mod disassembler;
pub mod disc;
pub mod echo;
pub mod emulator;
pub mod fade;
pub mod fs;
pub mod hideur;
#[cfg(feature = "hfe")]
pub mod hxcfe;
pub mod img2cpc;
pub mod locomotive;
pub mod snapshot;
pub mod tracker;
pub mod xfer;
pub mod zik2cpc;

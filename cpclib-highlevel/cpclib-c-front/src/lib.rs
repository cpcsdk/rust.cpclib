//! From the tokens of the preprocessor to the [`ir`]: grammar, types, constant
//! folding, and the checks made on the whole program (see [`program`]).

pub mod build;
mod eval;
pub mod inline;
pub mod ir;
mod parser;
pub mod program;
pub mod types;

pub use parser::{Front, FrontOptions};

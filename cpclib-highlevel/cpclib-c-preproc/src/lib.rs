//! Phases 1 to 4 of C: from the text of the sources to the tokens the parser
//! reads, all the directives having been executed.
//!
//! Two additions exist for the sake of assembly. `#include_asm "file.asm"`
//! gives a [`Kind::IncludeAsm`] token, the file itself never being read here,
//! and everything between `__asm` and `__endasm` is kept verbatim in a
//! [`Kind::Asm`] token, as `#4000`, `;` or `'` do not mean in BASM what they
//! mean in C.

mod lexer;
mod preprocess;

use std::rc::Rc;

pub use lexer::{decode_char, decode_string};
pub use preprocess::{Options, number, preprocess};

/// A range of bytes in one of the [`Sources`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loc {
    pub file: u32,
    pub start: u32,
    pub end: u32
}

/// An error, and where the user has to look.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub loc: Loc,
    pub message: String,
    /// Other places that explain the error
    pub notes: Vec<(Loc, String)>
}

impl Diagnostic {
    pub fn new(loc: Loc, message: impl Into<String>) -> Self {
        Self {
            loc,
            message: message.into(),
            notes: Vec::new()
        }
    }

    pub fn note(mut self, loc: Loc, message: impl Into<String>) -> Self {
        self.notes.push((loc, message.into()));
        self
    }
}

/// One file that has been read
#[derive(Clone, Debug)]
pub struct Source {
    pub name: String,
    pub text: Rc<str>
}

/// All the files read so far. Shared by every file of a program, so that a
/// [`Loc`] is enough to find a text back.
#[derive(Clone, Debug, Default)]
pub struct Sources(pub Vec<Source>);

impl Sources {
    pub fn add(&mut self, name: impl Into<String>, text: impl Into<Rc<str>>) -> u32 {
        self.0.push(Source {
            name: name.into(),
            text: text.into()
        });
        (self.0.len() - 1) as u32
    }

    pub fn get(&self, file: u32) -> &Source {
        &self.0[file as usize]
    }

    /// 1-based line of the beginning of `loc`
    pub fn line(&self, loc: Loc) -> usize {
        let text = self.get(loc.file).text.as_bytes();
        let end = (loc.start as usize).min(text.len());
        text[..end].iter().filter(|c| **c == b'\n').count() + 1
    }

    /// The whole line `loc` begins on, without its indentation
    pub fn line_text(&self, loc: Loc) -> &str {
        self.get(loc.file)
            .text
            .lines()
            .nth(self.line(loc) - 1)
            .unwrap_or("")
            .trim()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Ident,
    Number,
    /// A character literal, quotes included
    Char,
    /// A string literal, quotes included
    Str,
    Punct,
    /// What is between `__asm` and `__endasm`
    Asm,
    /// The resolved path of a BASM file
    IncludeAsm,
    /// Something that is not C. Only an error when it is not skipped by a `#if`
    Bad(&'static str)
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub text: Rc<str>,
    pub loc: Loc,
    /// First token of its line
    pub bol: bool,
    /// Preceded by a blank
    pub space: bool,
    /// The macros that must not be expanded again in this token
    #[doc(hidden)]
    pub hide: Rc<[Rc<str>]>
}

impl Token {
    /// An empty token, for what is not written in any file
    pub fn synthetic(loc: Loc) -> Self {
        Self {
            kind: Kind::Punct,
            text: "".into(),
            loc,
            bol: true,
            space: false,
            hide: Rc::new([])
        }
    }

    pub fn is(&self, text: &str) -> bool {
        matches!(self.kind, Kind::Ident | Kind::Punct) && &*self.text == text
    }
}

/// Whether it can be a part of a longer operator
fn combines(token: &Token) -> bool {
    token.kind == Kind::Punct
        && !matches!(
            &*token.text,
            "(" | ")" | "[" | "]" | "{" | "}" | "," | ";" | "?" | "~"
        )
}

/// The tokens as text, for `-E`
pub fn to_text(tokens: &[Token]) -> String {
    let mut out = String::new();
    let mut previous: Option<&Token> = None;
    for token in tokens {
        // what a macro puts side by side is not one token
        let glued = previous.is_some_and(|p| {
            (p.loc.file, p.loc.end) != (token.loc.file, token.loc.start)
                && ((combines(p) && combines(token))
                    || (p.kind != Kind::Punct && token.kind != Kind::Punct))
        });
        previous = Some(token);
        if token.bol && !out.is_empty() {
            out.push('\n');
        }
        else if token.space || glued {
            out.push(' ');
        }
        match token.kind {
            Kind::Asm => {
                out.push_str("__asm");
                out.push_str(&token.text);
                out.push_str("__endasm");
            },
            Kind::IncludeAsm => {
                out.push_str("#include_asm \"");
                out.push_str(&token.text);
                out.push('"');
            },
            _ => out.push_str(&token.text)
        }
    }
    out.push('\n');
    out
}

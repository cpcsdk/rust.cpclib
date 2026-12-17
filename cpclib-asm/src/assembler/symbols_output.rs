use std::io::Write;
use std::str::FromStr;

use cpclib_common::itertools::Itertools;
use cpclib_chunks::{AceSymbol, AceSymbolChunk, AceSymbolType, RemuChunk, RemuEntry};
use cpclib_tokens::ExprResult;
use cpclib_tokens::symbols::{Symbol, SymbolsTableTrait, Value};

pub const NEVER_EXPORTED_SYMBOLS: &[&str] =
    &["$", "$$", "BASM_VERSION", "BASM", "BASM_FEATURE_HFE"];

pub enum SymbolOutputFormat {
    Basm,
    Winape
}

impl SymbolOutputFormat {
    pub fn format(&self, k: &Symbol, v: &Value) -> (String, Vec<cpclib_tokens::ExprWarning>) {
        match self {
            SymbolOutputFormat::Basm => {
                match v {
                    Value::Address(a) => {
                        (format!("{} equ #{:04X}", k.value(), a.address()), vec![])
                    },
                    Value::Expr(ExprResult::Value(i)) => {
                        (format!("{} equ #{:04X}", k.value(), i), vec![])
                    },
                    Value::Expr(ExprResult::Bool(b)) => {
                        (format!("{} equ {}", k.value(), *b), vec![])
                    },
                    Value::Expr(e @ ExprResult::Float(_f)) => {
                        let (i, warnings) = e.int().unwrap(); // Float always succeeds
                        (format!("{} equ #{:04X}", k.value(), i), warnings)
                    },
                    Value::Expr(ExprResult::String(s)) => {
                        (format!("{} equ {}", k.value(), s), vec![])
                    },
                    Value::Expr(l @ ExprResult::List(_)) => {
                        (format!("{} equ {}", k.value(), l), vec![])
                    },
                    Value::Expr(m @ ExprResult::Matrix { .. }) => {
                        (format!("{} equ {}", k.value(), m), vec![])
                    },

                    Value::Expr(ExprResult::Char(c)) => {
                        let c = *c as char;
                        (
                            format!(
                                "{} equ '{}{}'",
                                k.value(),
                                if c == '\'' { "\\" } else { "" },
                                c
                            ),
                            vec![]
                        )
                    },

                    _ => unimplemented!("{:?}", v)
                }
            },
            SymbolOutputFormat::Winape => {
                match v {
                    Value::Address(a) => (format!("{} #{:X}", k.value(), a.address()), vec![]),
                    Value::Expr(ExprResult::Value(i)) => {
                        (format!("{} #{:X}", k.value(), i), vec![])
                    },
                    Value::Expr(ExprResult::Bool(b)) => (format!("{} {}", k.value(), *b), vec![]),
                    Value::Expr(e @ ExprResult::Float(_f)) => {
                        let (i, warnings) = e.int().unwrap(); // Float always succeeds
                        (format!("{} #{:X}", k.value(), i), warnings)
                    },
                    Value::Expr(ExprResult::String(_s)) => {
                        ("".to_owned(), vec![]) // ignored by winape
                    },
                    Value::Expr(_l @ ExprResult::List(_)) => {
                        ("".to_owned(), vec![]) // ignored by winape
                    },
                    Value::Expr(_m @ ExprResult::Matrix { .. }) => {
                        ("".to_owned(), vec![]) // ignored by winape
                    },

                    _ => unimplemented!("{:?}", v)
                }
            }
        }
    }
}

impl FromStr for SymbolOutputFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "basm" => Ok(Self::Basm),
            "winape" => Ok(Self::Winape),
            _ => Err(format!("Wrong symbol format {s}"))
        }
    }
}

/// Manage the generation of the symbols output.
/// Could be parametrize by some directives
#[derive(Clone)]
pub struct SymbolOutputGenerator {
    forbidden: Vec<Symbol>,
    allowed: Vec<Symbol>,

    all_forbidden: bool,
    all_allowed: bool
}

impl Default for SymbolOutputGenerator {
    fn default() -> Self {
        Self {
            forbidden: Vec::new(),
            allowed: Vec::new(),

            all_forbidden: false,
            all_allowed: true
        }
    }
}

impl SymbolOutputGenerator {
    fn symbol_to_u16(v: &Value) -> Option<u16> {
        match v {
            Value::Address(a) => Some(a.address()),
            Value::Expr(ExprResult::Value(i)) => Some(*i as u16),
            Value::Expr(ExprResult::Bool(b)) => Some(*b as u16),
            Value::Expr(_e @ ExprResult::Float(_f)) => None,
            Value::Expr(ExprResult::String(_s)) => None,
            Value::Expr(_l @ ExprResult::List(_)) => None,
            Value::Expr(_m @ ExprResult::Matrix { .. }) => None,

            _ => None
        }
    }

    pub fn build_ace_snapshot_chunk(&self, symbs: &impl SymbolsTableTrait) -> AceSymbolChunk {
        let mut symbols = Vec::new();

        for (k, v) in symbs
            .expression_symbol()
            .iter()
            .filter(|(s, _v)| self.keep_symbol(s))
            // a stable order: the table is a hash map, and the snapshot must not change from one build to the next
            .sorted_by_cached_key(|(s, _v)| (s.value().to_ascii_lowercase(), s.value().to_owned()))
        {
            // Get the symbol
            let k = k.value();

            // get a possible value when using u16
            let v = Self::symbol_to_u16(v);

            // TODO properly create the value by specifying a correct mem map type and symb type
            // store if we have a representation
            if let Some(v) = v {
                let symb = AceSymbol::new(
                    k,
                    v,
                    cpclib_chunks::AceMemMapType::Undefined,
                    AceSymbolType::Absolute
                );
                symbols.push(symb);
            }
        }

        let mut chunk = AceSymbolChunk::empty();
        chunk.add_symbols(symbols.into_iter());
        chunk
    }

    pub fn fill_remu_snapshot_chunk(&self, symbs: &impl SymbolsTableTrait, remu: &mut RemuChunk) {
        for (k, raw) in symbs
            .expression_symbol()
            .iter()
            .filter(|(s, _)| self.keep_symbol(s))
            .sorted_by_cached_key(|(s, _)| (s.value().to_ascii_lowercase(), s.value().to_owned()))
        {
            // Get the symbol
            let k = k.value();

            // get a possible value when using u16
            let v = Self::symbol_to_u16(raw);

            // TODO handle aliases
            if let Some(v) = v {
                let k = k.to_string();

                let entry = if raw.is_expr() {
                    RemuEntry::new_alias(k, v)
                }
                else {
                    let remu_bank = raw.address().unwrap().remu_bank();
                    RemuEntry::new_label(k, v, remu_bank as _)
                };

                remu.add_entry(&entry);
            }
        }
    }

    /// Generate the symbol table in w
    pub fn generate<W: Write>(
        &self,
        w: &mut W,
        symbs: &impl SymbolsTableTrait,
        format: SymbolOutputFormat
    ) -> std::io::Result<Vec<cpclib_tokens::ExprWarning>> {
        let mut warnings = Vec::new();
        for (k, v) in symbs
            .expression_symbol()
            .iter()
            .filter(|(s, _v)| self.keep_symbol(s))
            // case-insensitive, then exact: names differing only by case (bt_step, BT_STEP) keep one order
            .sorted_by_cached_key(|(s, _v)| (s.value().to_ascii_lowercase(), s.value().to_owned()))
        {
            let (line, w2) = format.format(k, v);
            writeln!(w, "{line}")?;
            warnings.extend(w2);
        }

        Ok(warnings)
    }

    /// Returns true if the symbol needs to be printed
    pub fn keep_symbol(&self, sym: &Symbol) -> bool {
        assert!(self.all_allowed ^ self.all_forbidden);

        let value = sym.value();

        if NEVER_EXPORTED_SYMBOLS.contains(&value) || value.starts_with(".__hidden__") {
            false
        }
        else if self.all_allowed {
            !Self::is_included(&self.forbidden, sym)
        }
        else
        // if self.all_forbidden
        {
            Self::is_included(&self.allowed, sym)
        }
    }

    fn is_included(list: &[Symbol], sym: &Symbol) -> bool {
        list.iter().any(|s2| {
            if *s2 == *sym {
                return true;
            }
            // `sym` is a member of `s2`'s own namespace when it starts with
            // "{s2}." - checked without `format!`'s per-comparison
            // allocation via `strip_prefix` + a plain `starts_with('.')` on
            // what's left.
            sym.value()
                .strip_prefix(s2.value())
                .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    pub fn forbid_all_symbols(&mut self) {
        self.forbidden.clear();
        self.all_forbidden = true;
        self.all_allowed = false;
    }

    pub fn allow_all_symbols(&mut self) {
        self.allowed.clear();
        self.all_allowed = true;
        self.all_forbidden = false;
    }

    pub fn forbid_symbol<S: Into<Symbol>>(&mut self, s: S) {
        self.forbidden.push(s.into());
    }

    pub fn allow_symbol<S: Into<Symbol>>(&mut self, s: S) {
        self.allowed.push(s.into());
    }
}

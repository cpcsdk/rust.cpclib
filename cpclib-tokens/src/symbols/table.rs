use std::collections::HashSet;
use std::ops::{Deref, DerefMut, Neg};
use std::sync::atomic::{AtomicI32, Ordering};

use ahash::AHashMap as HashMap;
#[cfg(feature = "rayon")]
use cpclib_common::rayon::prelude::*;
use cpclib_common::smallvec::{SmallVec, smallvec};
use cpclib_common::smol_str::ToSmolStr;
use cpclib_common::{
    PatternExpr, PatternExprBinaryOp, PatternExprUnaryOp, parse_pattern_expr,
    parse_pattern_number_literal, strsim
};

use crate::symbols::{
    PhysicalAddress, Struct, Symbol, SymbolError, SymbolFor, Value, ValueAndSource, ValueMacro
};
use crate::{ExprResult, LabelPrefix};

fn ast_to_error_label(ast: &PatternExpr) -> String {
    match ast {
        PatternExpr::Number(v) => v.to_string(),
        PatternExpr::Bool(v) => v.to_string(),
        PatternExpr::Char(v) => format!("'{}'", *v as char),
        PatternExpr::Identifier(v) => v.clone(),
        PatternExpr::Unary { op, expr } => {
            let op = match op {
                PatternExprUnaryOp::Not => "!",
                PatternExprUnaryOp::BinaryNot => "~",
                PatternExprUnaryOp::Neg => "-"
            };
            format!("{op}{}", ast_to_error_label(expr))
        },
        PatternExpr::Binary { op, left, right } => {
            let op = match op {
                PatternExprBinaryOp::Add => "+",
                PatternExprBinaryOp::Sub => "-",
                PatternExprBinaryOp::Mul => "*",
                PatternExprBinaryOp::Div => "/",
                PatternExprBinaryOp::Mod => "%",
                PatternExprBinaryOp::ShiftLeft => "<<",
                PatternExprBinaryOp::ShiftRight => ">>",
                PatternExprBinaryOp::BitAnd => "&",
                PatternExprBinaryOp::BitXor => "^",
                PatternExprBinaryOp::BitOr => "|",
                PatternExprBinaryOp::Equal => "==",
                PatternExprBinaryOp::Different => "!=",
                PatternExprBinaryOp::LowerOrEqual => "<=",
                PatternExprBinaryOp::StrictlyLower => "<",
                PatternExprBinaryOp::GreaterOrEqual => ">=",
                PatternExprBinaryOp::StrictlyGreater => ">",
                PatternExprBinaryOp::BooleanAnd => "&&",
                PatternExprBinaryOp::BooleanOr => "||"
            };
            format!(
                "({} {op} {})",
                ast_to_error_label(left),
                ast_to_error_label(right)
            )
        }
    }
}

/// Public signature of symbols functions
/// TODO add all the other methods
pub trait SymbolsTableTrait {
    /// Return the symbols that correspond to integer values
    fn expression_symbol(&self) -> Vec<(&Symbol, &ValueAndSource)>;

    /// Return true if the symbol has already been used in an expression
    fn is_used<S>(&self, symbol: S) -> bool
    where
        Symbol: From<S>,
        S: AsRef<str>;

    /// Add a symbol to the list of used symbols
    fn use_symbol<S>(&mut self, symbol: S) -> Result<(), SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;

    /// Return the integer value corredponding to this symbol (if any)
    fn int_value<S>(&self, symbol: S) -> Result<Option<i32>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;

    fn any_value<S>(&self, symbol: S) -> Result<Option<&ValueAndSource>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;
    fn counter_value<S>(&self, symbol: S) -> Result<Option<i32>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;
    fn macro_value<S>(&self, symbol: S) -> Result<Option<&ValueMacro>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;
    fn struct_value<S>(&self, symbol: S) -> Result<Option<&Struct>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;
    fn address_value<S>(&self, symbol: S) -> Result<Option<&PhysicalAddress>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;

    fn remove_symbol<S>(&mut self, symbol: S) -> Result<Option<ValueAndSource>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;

    fn assign_symbol_to_value<S, V: Into<ValueAndSource>>(
        &mut self,
        symbol: S,
        value: V
    ) -> Result<Option<ValueAndSource>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>;

    fn enter_namespace(&mut self, namespace: &str);
    fn leave_namespace(&mut self) -> Result<Symbol, SymbolError>;
}

#[derive(Debug, Clone, Default)]
struct TableFrame(HashMap<Symbol, ValueAndSource>);

impl Deref for TableFrame {
    type Target = HashMap<Symbol, ValueAndSource>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for TableFrame {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Contains the variables and parameters for the successive calls
/// of hand written functions.
/// This allows to play properly with recursive ones
#[derive(Debug, Clone, Default)]
struct FunctionsStack {
    active: Vec<TableFrame>,
    /// Frames `leave_function` popped, `clear()`ed but with their allocated
    /// capacity kept - reused by the next `enter_function` instead of
    /// starting every single function call from a fresh, empty `HashMap`
    /// (which then has to regrow through the same sequence of resizes as
    /// the previous call's frame already went through, every time - a
    /// user-function-heavy file calls this thousands of times). `clear()`
    /// keeps the capacity but not the entries, so this is still correct for
    /// a differently-shaped call: it only ever saves an allocation, never
    /// leaks a previous call's bindings into the next one.
    pool: Vec<TableFrame>
}

#[allow(dead_code)]
impl FunctionsStack {
    pub fn len(&self) -> usize {
        self.active.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Create the frame for the current function
    pub fn enter_function(&mut self) {
        let frame = self.pool.pop().unwrap_or_default();
        self.active.push(frame);
    }

    /// Destroy the frame of the current function. Its own only caller
    /// (`SymbolsTable::leave_function`) discards the bindings, so this
    /// clears and pools the frame for reuse rather than returning (and
    /// thereby having to clone) them.
    pub fn leave_function(&mut self) {
        let mut frame = self.active.pop().unwrap(); // must failed when called for nothing
        frame.clear();
        self.pool.push(frame);
    }

    /// Provide the frame for the current function call
    pub fn current_frame(&self) -> Option<&TableFrame> {
        self.active.last()
    }

    /// Mutably provide the frame for the current function call
    pub fn current_frame_mut(&mut self) -> Option<&mut TableFrame> {
        self.active.last_mut()
    }
}

/// Handle Tree like maps.
#[derive(Debug, Clone, Default)]
struct ModuleSymbolTable {
    current: TableFrame,
    children: HashMap<Symbol, ModuleSymbolTable>
}

impl Deref for ModuleSymbolTable {
    type Target = TableFrame;

    fn deref(&self) -> &Self::Target {
        &self.current
    }
}

impl DerefMut for ModuleSymbolTable {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.current
    }
}

#[allow(dead_code)]
impl ModuleSymbolTable {
    /// Add a new branch in the module tree
    fn add_children(&mut self, new: Symbol) {
        self.children.insert(new, ModuleSymbolTable::default());
    }

    /// Check if the current module has this children
    fn has_children(&self, children: &Symbol) -> bool {
        self.children.contains_key(children)
    }

    fn children(&self, children: &Symbol) -> Option<&ModuleSymbolTable> {
        self.children.get(children)
    }

    fn children_mut(&mut self, children: &Symbol) -> Option<&mut ModuleSymbolTable> {
        self.children.get_mut(children)
    }

    fn iter(&self) -> ModuleSymbolTableIterator<'_> {
        ModuleSymbolTableIterator::new(self)
    }
}

struct ModuleSymbolTableIterator<'t> {
    others: Vec<&'t ModuleSymbolTable>,
    current: std::collections::hash_map::Iter<'t, Symbol, ValueAndSource>
}

struct BalancedBracedSegmentsIter<'a> {
    iter: std::str::CharIndices<'a>,
    start: Option<usize>,
    depth: usize
}

impl<'a> BalancedBracedSegmentsIter<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            iter: text.char_indices(),
            start: None,
            depth: 0
        }
    }
}

impl Iterator for BalancedBracedSegmentsIter<'_> {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<Self::Item> {
        for (idx, ch) in &mut self.iter {
            match ch {
                '{' => {
                    if self.depth == 0 {
                        self.start = Some(idx);
                    }
                    self.depth += 1;
                },
                '}' => {
                    if self.depth == 0 {
                        continue;
                    }

                    self.depth -= 1;
                    if self.depth == 0
                        && let Some(begin) = self.start.take()
                    {
                        return Some((begin, idx + 1));
                    }
                },
                _ => {}
            }
        }

        None
    }
}

impl<'t> ModuleSymbolTableIterator<'t> {
    fn new(table: &'t ModuleSymbolTable) -> Self {
        Self {
            others: table.children.values().collect(),
            current: table.current.iter()
        }
    }
}
impl<'t> Iterator for ModuleSymbolTableIterator<'t> {
    type Item = (&'t Symbol, &'t ValueAndSource);

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.current.next();
        if current.is_some() {
            current
        }
        else if let Some(next) = self.others.pop() {
            let current = next.current.iter();
            self.others.extend(next.children.values());
            self.current = current;
            self.current.next()
        }
        else {
            None
        }
    }
}

#[derive(Debug)]
#[allow(missing_docs)]
pub struct SymbolsTable {
    /// Tree of symbols. The default one is the root. build and maintained all over assembling
    map: ModuleSymbolTable,

    /// the frame specific to the call of user defined functions in order to make them reentrant
    functions_stack: FunctionsStack,

    /// A kind of clone of map that contains only the information of the current pass
    current_pass_map: ModuleSymbolTable,

    dummy: bool,
    /// When true labels are case-sensitive; when false they are normalised to uppercase.
    case_sensitive: bool,
    current_global_label: Symbol, //  Value of the current label to allow local labels
    // Stack of namespaces
    namespace_stack: Vec<Symbol>,

    // list of symbols that are assignable (i.e. modified programmatically)
    assignable: HashSet<Symbol>,
    seed_stack: Vec<usize>, // stack of seeds for nested repeat to properly interpret the @ symbol

    /// Contains all the symbols that have been used in expressions
    used_symbols: HashSet<Symbol>,

    counters: Vec<ExprResult>,

    /// Counter for proximity labels (_). Starts at -1 (no proximity label defined yet)
    proximity_label_counter: AtomicI32
}

impl Default for SymbolsTable {
    fn default() -> Self {
        let mut map = ModuleSymbolTable::default();
        map.add_children("".to_owned().into());
        Self {
            map: map.clone(),
            current_pass_map: map.clone(),
            dummy: false,
            case_sensitive: true,
            current_global_label: "".into(),
            assignable: Default::default(),
            seed_stack: Vec::new(),
            namespace_stack: Vec::new(),
            used_symbols: HashSet::new(),
            counters: Default::default(),
            functions_stack: Default::default(),
            proximity_label_counter: AtomicI32::new(-1)
        }
    }
}

impl Clone for SymbolsTable {
    fn clone(&self) -> Self {
        Self {
            map: self.map.clone(),
            functions_stack: self.functions_stack.clone(),
            current_pass_map: self.current_pass_map.clone(),
            dummy: self.dummy,
            case_sensitive: self.case_sensitive,
            current_global_label: self.current_global_label.clone(),
            namespace_stack: self.namespace_stack.clone(),
            assignable: self.assignable.clone(),
            seed_stack: self.seed_stack.clone(),
            used_symbols: self.used_symbols.clone(),
            counters: self.counters.clone(),
            // Clone the atomic by loading its current value
            proximity_label_counter: AtomicI32::new(
                self.proximity_label_counter.load(Ordering::Relaxed)
            )
        }
    }
}

/// Local/global label handling code
#[allow(dead_code)]
impl SymbolsTable {
    /// Return top-level balanced `{...}` byte ranges found in `text` as an iterator.
    ///
    /// Returned tuples are `(start, end)` where `end` is exclusive.
    /// Example: `A{{x} + 1}B{y}` => ranges for `{{x} + 1}` and `{y}`.
    fn collect_balanced_braced_segments(text: &str) -> BalancedBracedSegmentsIter<'_> {
        BalancedBracedSegmentsIter::new(text)
    }

    /// Every bare identifier referenced inside a `{...}` "labels
    /// generation" segment of `text` (see `extend_local_and_patterns_for_symbol`'s
    /// own doc comment) - e.g. `"foo_{i}"` yields `["i"]`, `"foo_{i+1}"`
    /// also yields `["i"]`. Best-effort and read-only, purely to feed
    /// symbol-usage tracking (`Env::track_used_symbols`) so a loop counter
    /// only ever referenced through `{...}` interpolation in a label isn't
    /// flagged as unused - a segment that fails to parse as a
    /// `PatternExpr` is silently skipped rather than erroring, since being
    /// wrong here must never affect real assembly, only that diagnostic's
    /// accuracy.
    pub fn identifiers_referenced_in_patterns(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (start, end) in Self::collect_balanced_braced_segments(text) {
            let inner = &text[start + 1..end - 1];
            match parse_pattern_expr(inner) {
                Ok(ast) => ast.identifiers_used(&mut out),
                // `collect_balanced_braced_segments` only finds top-level
                // segments (e.g. the outer braces of `{{x}+1}`), so a
                // segment whose content itself embeds further `{...}`
                // (nested interpolation) doesn't parse as a bare
                // `PatternExpr` on its own - recurse into its raw text to
                // find those instead.
                Err(_) => out.extend(Self::identifiers_referenced_in_patterns(inner))
            }
        }
        out
    }

    fn eval_pattern_expression(&self, expression: &str) -> Result<ExprResult, SymbolError> {
        let parsed = parse_pattern_expr(expression)
            .map_err(|_| SymbolError::CannotModify(expression.to_string().into()))?;
        self.eval_pattern_ast(&parsed)
    }

    fn eval_pattern_ast(&self, ast: &PatternExpr) -> Result<ExprResult, SymbolError> {
        match ast {
            PatternExpr::Number(v) => Ok((*v).into()),
            PatternExpr::Bool(v) => Ok((*v).into()),
            PatternExpr::Char(v) => Ok((*v).into()),
            PatternExpr::Identifier(ident) => self.resolve_pattern_identifier(ident),
            PatternExpr::Unary { op, expr } => {
                let value = self.eval_pattern_ast(expr)?;
                match op {
                    PatternExprUnaryOp::Not => {
                        value
                            .not()
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprUnaryOp::BinaryNot => {
                        value
                            .binary_not()
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprUnaryOp::Neg => {
                        value
                            .neg()
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                }
            },
            PatternExpr::Binary { op, left, right } => {
                let lhs = self.eval_pattern_ast(left)?;
                let rhs = self.eval_pattern_ast(right)?;
                match op {
                    PatternExprBinaryOp::Add => {
                        (lhs + rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::Sub => {
                        (lhs - rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::Mul => {
                        (lhs * rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::Div => {
                        (lhs / rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::Mod => {
                        (lhs % rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::ShiftLeft => {
                        (lhs << rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::ShiftRight => {
                        (lhs >> rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::BitAnd => {
                        (lhs & rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::BitXor => {
                        (lhs ^ rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::BitOr => {
                        (lhs | rhs)
                            .map_err(|_| SymbolError::CannotModify(ast_to_error_label(ast).into()))
                    },
                    PatternExprBinaryOp::Equal => Ok((lhs == rhs).into()),
                    PatternExprBinaryOp::Different => Ok((lhs != rhs).into()),
                    PatternExprBinaryOp::LowerOrEqual => Ok((lhs <= rhs).into()),
                    PatternExprBinaryOp::StrictlyLower => Ok((lhs < rhs).into()),
                    PatternExprBinaryOp::GreaterOrEqual => Ok((lhs >= rhs).into()),
                    PatternExprBinaryOp::StrictlyGreater => Ok((lhs > rhs).into()),
                    PatternExprBinaryOp::BooleanAnd => {
                        Ok((lhs.bool().map_err(|_| {
                            SymbolError::CannotModify(ast_to_error_label(ast).into())
                        })? && rhs.bool().map_err(|_| {
                            SymbolError::CannotModify(ast_to_error_label(ast).into())
                        })?)
                        .into())
                    },
                    PatternExprBinaryOp::BooleanOr => {
                        Ok((lhs.bool().map_err(|_| {
                            SymbolError::CannotModify(ast_to_error_label(ast).into())
                        })? || rhs.bool().map_err(|_| {
                            SymbolError::CannotModify(ast_to_error_label(ast).into())
                        })?)
                        .into())
                    },
                }
            }
        }
    }

    fn resolve_pattern_identifier(&self, identifier: &str) -> Result<ExprResult, SymbolError> {
        let value = if let Some(value) = self.any_value::<&str>(identifier)? {
            Some(value)
        }
        else {
            let braced = format!("{{{identifier}}}");
            self.any_value::<&str>(&braced)?
        };

        match value.map(|vl| vl.value()) {
            Some(Value::Expr(val)) => Ok(val.clone()),
            Some(Value::Address(val)) => Ok(val.address().into()),
            Some(Value::Struct(s)) => Ok(s.len(self).into()),
            Some(Value::String(val)) => Ok(val.into()),
            Some(Value::Counter(val)) => Ok((*val).into()),
            Some(_) => Err(SymbolError::CannotModify(identifier.to_string().into())),
            None => {
                parse_pattern_number_literal(identifier)
                    .map(ExprResult::from)
                    .ok_or_else(|| SymbolError::WrongSymbol(identifier.to_string().into()))
            },
        }
    }

    pub fn enter_function(&mut self) {
        self.functions_stack.enter_function();
    }

    pub fn leave_function(&mut self) {
        self.functions_stack.leave_function();
    }

    pub fn new_pass(&mut self) {
        // The previous pass's symbol count is a good estimate for this one
        // (assembly is deterministic pass-over-pass once mostly converged,
        // so the same symbols get (re)defined every time) - reserving it
        // up front avoids `current_pass_map` regrowing from empty through
        // the same sequence of hashmap resizes on every single pass, for a
        // real project's full symbol count (thousands of labels/EQUs).
        let estimated_capacity = self.current_pass_map.len();
        self.current_pass_map = ModuleSymbolTable::default();
        self.current_pass_map.add_children("".to_owned().into());
        self.current_pass_map.reserve(estimated_capacity);
        // Reset proximity label counter for each pass
        self.proximity_label_counter.store(-1, Ordering::Relaxed);
    }

    pub fn used_symbols(&self) -> impl Iterator<Item = &Symbol> {
        self.used_symbols.iter()
    }

    pub fn available_symbols(&self) -> impl Iterator<Item = &Symbol> {
        self.map.keys()
    }

    /// Setup the current label for local to global labels conversions
    #[inline]
    pub fn set_current_global_label<S>(&mut self, symbol: S) -> Result<(), SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let label = Symbol::from(symbol);

        if !label.value().starts_with('.') && !label.value().starts_with('@') {
            if label.value().contains('.') {
                return Err(SymbolError::WrongSymbol(label));
            }
            self.current_global_label =
                self.extend_local_and_patterns_for_symbol::<Symbol>(label)?;
        }

        Ok(())
    }

    #[inline]
    pub fn get_current_label(&self) -> &Symbol {
        &self.current_global_label
    }

    /// Some symbols are local and need to be converted to their global value.
    /// Some have expressions that need to be expended
    #[inline]
    pub fn extend_local_and_patterns_for_symbol<S>(&self, symbol: S) -> Result<Symbol, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        // Fast path: an ordinary identifier (no `{...}` pattern, no `.`/`@`
        // prefix, and not one of the three literal proximity-label tokens
        // `_`/`_+`/`_-` - note this is a whole-string equality check, not a
        // "starts with `_`" one, so `MY_LABEL`/`_helper` are unaffected)
        // needs none of the `String`-allocating machinery below - this is
        // the overwhelmingly common case (a plain label reference), hit on
        // every expression resolution, every pass, and used to cost ~4 heap
        // allocations for nothing.
        let s = symbol.as_ref();
        let is_plain = !s.contains('{')
            && !s.starts_with('.')
            && !s.starts_with('@')
            && s != "_"
            && s != "_+"
            && s != "_-";
        if is_plain {
            return Ok(if self.case_sensitive {
                symbol.into()
            }
            else {
                s.to_uppercase().into()
            });
        }

        let symbol: Symbol = symbol.into();
        let mut symbol = symbol.value().to_owned();
        // dbg!("Input", &symbol);

        // handle the labels build with patterns
        let input_symbol = symbol.clone();
        let mut output_symbol = String::with_capacity(input_symbol.len());
        let mut cursor = 0usize;
        let mut has_replacement = false;

        for (start, end) in Self::collect_balanced_braced_segments(&input_symbol)
            .filter(|(start, end)| !(*start == 0 && *end == input_symbol.len()))
        {
            has_replacement = true;
            output_symbol.push_str(&input_symbol[cursor..start]);
            let local_expr = &input_symbol[start + 1..end - 1]; // remove {}

            let local_value = match self.any_value::<&str>(local_expr)?.map(|vl| vl.value()) {
                Some(Value::String(s)) => s.to_string(),
                // Char and String ExprResult must expand to their bare value (no quotes)
                // because they are embedded inside a label name.
                Some(Value::Expr(ExprResult::Char(c))) => (*c as char).to_string(),
                Some(Value::Expr(ExprResult::String(s))) => s.to_string(),
                Some(Value::Expr(e)) => e.to_string(),
                Some(Value::Counter(e)) => e.to_string(),
                _ => {
                    // Expand nested `{symbol}` placeholders before evaluating arithmetic.
                    let local_expr_for_eval = self
                        .extend_local_and_patterns_for_symbol::<&str>(local_expr)?
                        .value()
                        .to_owned();

                    self.eval_pattern_expression(&local_expr_for_eval)?
                        .to_string()
                }
            };

            output_symbol.push_str(&local_value);
            cursor = end;
        }

        // make the replacement
        if has_replacement {
            output_symbol.push_str(&input_symbol[cursor..]);
            symbol = output_symbol;
        }

        // Local symbols are expensed with their global symbol
        if symbol.starts_with('.') {
            symbol = self.current_global_label.clone().value().to_owned() + &symbol;
        }

        // handle the hidden labels from repeats
        if symbol.starts_with('@') {
            match self.seed_stack.last() {
                Some(seed) => {
                    // we need to rewrite the symbol name to make it unique
                    symbol = format!(".__hidden__{}__{}", seed, &symbol[1..]);
                },
                None => {
                    // we cannot have a symbol with @ here
                    return Err(SymbolError::WrongSymbol(symbol.into()));
                }
            }
        }

        // Handle proximity labels (inspired by spasm-ng/rasm)
        // _ is an anonymous proximity label, _+ refers to next, _- refers to previous
        if symbol == "_" {
            // Defining a proximity label - use counter+1 (will be incremented separately)
            let counter = self.proximity_label_counter.load(Ordering::Relaxed) + 1;
            symbol = format!("LPR{}OX", counter);
        }
        else if symbol == "_+" {
            // Forward reference to next proximity label
            let counter = self.proximity_label_counter.load(Ordering::Relaxed) + 1;
            symbol = format!("LPR{}OX", counter + 1);
        }
        else if symbol == "_-" {
            // Backward reference to previous proximity label
            let counter = self.proximity_label_counter.load(Ordering::Relaxed) + 1;
            if counter <= 0 {
                return Err(SymbolError::WrongSymbol(
                    "Cannot use _- before declaring _ proximity label".into()
                ));
            }
            symbol = format!("LPR{}OX", counter);
        }

        // Normalise the fully-expanded symbol for case-insensitive tables.
        let symbol: Symbol = if self.case_sensitive {
            symbol.into()
        }
        else {
            symbol.to_uppercase().into()
        };
        // dbg!("output", &symbol);

        Ok(symbol)
    }

    /// Normalise a symbol name according to the table's case-sensitivity setting.
    #[inline]
    pub fn normalize_symbol<S>(&self, symbol: S) -> Symbol
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        if self.case_sensitive {
            symbol.into()
        }
        else {
            symbol.as_ref().to_uppercase().into()
        }
    }

    /// Return whether the table is case-sensitive.
    #[inline]
    pub fn is_case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    /// Builder-style setter for the case-sensitivity flag.
    #[inline]
    pub fn with_case_sensitive(mut self, case_sensitive: bool) -> Self {
        self.case_sensitive = case_sensitive;
        self
    }

    /// Setup the current label for local to global labels conversions (alias of set_current_global_label)
    #[inline]
    pub fn set_current_label<S>(&mut self, symbol: S) -> Result<(), SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        self.set_current_global_label(symbol)
    }

    /// Increment the proximity label counter. Call this ONCE when encountering a _ label definition.
    pub fn increment_proximity_counter(&self) {
        self.proximity_label_counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Module handling code
impl SymbolsTable {
    /// Retrieve the map for the currently selected module
    #[inline]
    #[allow(dead_code)]
    fn current_module_map(&self) -> &ModuleSymbolTable {
        if self.namespace_stack.is_empty() {
            &self.map
        }
        else {
            self.module_map(&self.namespace_stack)
        }
    }

    /// Retrieve the mutable map for the currently selected module
    #[inline]
    #[allow(dead_code)]
    fn current_module_map_mut(&mut self) -> &mut ModuleSymbolTable {
        if self.namespace_stack.is_empty() {
            &mut self.map
        }
        else {
            let stack = self.namespace_stack.clone();
            self.module_map_mut(&stack)
        }
    }

    /// Retreive the map for the requested module
    #[inline]
    #[allow(dead_code)]
    fn module_map(&self, namespace: &[Symbol]) -> &ModuleSymbolTable {
        let mut current_map = &self.map;
        for current_namespace in namespace.iter() {
            current_map = current_map.children(current_namespace).unwrap();
        }
        current_map
    }

    #[inline]
    #[allow(dead_code)]
    fn module_map_mut(&mut self, namespace: &[Symbol]) -> &mut ModuleSymbolTable {
        let mut current_map = &mut self.map;
        for current_namespace in namespace.iter() {
            current_map = current_map.children_mut(current_namespace).unwrap();
        }
        current_map
    }

    /// Split the namespaces of the symbol
    #[inline]
    #[allow(dead_code)]
    fn split_namespaces(symbol: Symbol) -> Vec<Symbol> {
        symbol
            .value()
            .split(':')
            .map(|s| s.to_owned())
            .map(|s| s.into())
            .collect()
    }
}

impl SymbolsTableTrait for SymbolsTable {
    #[inline]
    fn expression_symbol(&self) -> Vec<(&Symbol, &ValueAndSource)> {
        self.map
            .iter()
            .filter(|(_k, v)| matches!(v.value(), Value::Expr(_) | Value::Address(_)))
            .collect()
    }

    #[inline]
    fn int_value<S>(&self, symbol: S) -> Result<Option<i32>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        Ok(self
            .any_value(symbol)?
            .and_then(|v| v.integer())
            .or(if self.dummy { Some(1i32) } else { None }))
    }

    #[inline]
    fn assign_symbol_to_value<S, V: Into<ValueAndSource>>(
        &mut self,
        symbol: S,
        value: V
    ) -> Result<Option<ValueAndSource>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_readable_symbol(symbol)?;
        let value = value.into();

        if !self.assignable.contains(&symbol) && self.map.contains_key(&symbol) {
            return Err(SymbolError::CannotModify(symbol));
        }

        let frame = if let Some(frame) = self.functions_stack.current_frame_mut() {
            frame
        }
        else {
            self.assignable.insert(symbol.clone());
            self.current_pass_map.insert(symbol.clone(), value.clone());
            self.map.deref_mut()
        };

        Ok(frame.insert(symbol, value))
    }

    #[inline]
    fn enter_namespace(&mut self, namespace: &str) {
        self.namespace_stack.push(self.normalize_symbol(namespace))
    }

    #[inline]
    fn leave_namespace(&mut self) -> Result<Symbol, SymbolError> {
        match self.namespace_stack.pop() {
            Some(s) => Ok(s),
            None => Err(SymbolError::NoNamespaceActive)
        }
    }

    /// Returns the Value at the given key
    #[inline]
    fn any_value<S>(&self, symbol: S) -> Result<Option<&ValueAndSource>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        // `Symbol` wraps a `SmolStr` (inline for short strings), so this
        // conversion and the `.clone()` below are cheap - unlike the
        // `String` round-trip this replaced, which allocated on every
        // single call regardless of whether the symbol needed any of
        // `extend_readable_symbol`'s rewriting.
        let raw_symbol: Symbol = symbol.into();
        let extended = self.extend_readable_symbol::<Symbol>(raw_symbol.clone())?;

        if let Some(value) = self.lookup_symbol_in_visible_maps(&extended) {
            return Ok(Some(value));
        }

        // In nested REPEAT/MACRO scopes, @symbols may be defined with an outer seed
        // and read from an inner one. Fallback to older seeds.
        if raw_symbol.value().starts_with('@') {
            for seed in self.seed_stack.iter().rev() {
                let seeded_symbol = self.resolve_hidden_seeded_symbol(raw_symbol.value(), *seed);
                if let Some(value) = self.lookup_symbol_in_visible_maps(&seeded_symbol) {
                    return Ok(Some(value));
                }
            }
        }

        Ok(None)
    }

    #[inline]
    fn counter_value<S>(&self, symbol: S) -> Result<Option<i32>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        Ok(self
            .any_value(symbol)?
            .map(|v| v.counter())
            .map(|v| v.unwrap())
            .or(if self.dummy { Some(1i32) } else { None }))
    }

    #[inline]
    fn macro_value<S>(&self, symbol: S) -> Result<Option<&ValueMacro>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        Ok(self.any_value(symbol)?.map(|v| v.r#macro()).unwrap_or(None))
    }

    #[inline]
    fn struct_value<S>(&self, symbol: S) -> Result<Option<&Struct>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        Ok(self
            .any_value(symbol)?
            .map(|v| v.r#struct())
            .unwrap_or(None))
    }

    #[inline]
    fn address_value<S>(&self, symbol: S) -> Result<Option<&PhysicalAddress>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        Ok(self.any_value(symbol)?.map(|v| v.address()).unwrap_or(None))
    }

    /// Remove the given symbol name from the table. (used by undef)
    #[inline]
    fn remove_symbol<S>(&mut self, symbol: S) -> Result<Option<ValueAndSource>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol: Symbol = symbol.into();

        // A removed symbol is a wholly fresh binding if the same name is
        // ever reused later (e.g. a REPEAT/ITERATE/FOR counter name reused
        // across two separate, non-nested loops) - clear its "used" flag
        // too, not just its value, so `is_used` doesn't leak a stale
        // answer from an unrelated, earlier binding of the same name.
        if let Ok(extended) = self.extend_readable_symbol::<Symbol>(symbol.clone()) {
            self.used_symbols.remove(&extended);
        }

        // try to remove for the function first
        if let Some(frame) = self.functions_stack.current_frame_mut() {
            let res = frame.remove(&symbol);
            if res.is_some() {
                return Ok(res);
            }
        }

        // then to the assembler
        let symbol = self.extend_readable_symbol::<Symbol>(symbol)?;
        self.current_pass_map.remove(&symbol);
        Ok(self.map.remove(&symbol))
    }

    #[inline]
    fn is_used<S>(&self, symbol: S) -> bool
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_readable_symbol(symbol).unwrap();
        self.used_symbols.contains(&symbol)
    }

    #[inline]
    fn use_symbol<S>(&mut self, symbol: S) -> Result<(), SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_readable_symbol(symbol)?;
        self.used_symbols.insert(symbol);
        Ok(())
    }
}

impl SymbolsTable {
    #[inline]
    pub fn counter_depth(&self) -> usize {
        self.counters.len()
    }

    /// We are leaving the inner loop and remove its value
    pub fn pop_counter_value(&mut self) -> ExprResult {
        self.clear_counters_lut();
        let res = self.counters.pop().unwrap();
        self.rebuild_counters_lut();
        res
    }

    /// We are entering a new loop and add its value
    pub fn push_counter_value(&mut self, e: ExprResult) {
        self.clear_counters_lut();
        self.counters.push(e);
        self.rebuild_counters_lut();
    }

    fn clear_counters_lut(&mut self) {
        let mut key = "".to_owned();
        for _ in 0..self.counters.len() {
            key.push('#');
            self.remove_symbol(key.clone())
                .expect("[BUG] symbol {key} MUST be present");
        }
    }

    fn rebuild_counters_lut(&mut self) {
        let mut key = "".to_owned();
        for value in self.counters.clone() {
            key.push('#');
            self.assign_symbol_to_value(key.clone(), value).unwrap(); // Here we lost the location :(
        }
    }
}

impl SymbolsTable {
    #[inline]
    fn resolve_hidden_seeded_symbol(&self, raw_symbol: &str, seed: usize) -> Symbol {
        let hidden = format!(".__hidden__{}__{}", seed, &raw_symbol[1..]);
        self.normalize_symbol(hidden)
    }

    #[inline]
    fn lookup_symbol_in_visible_maps(&self, symbol: &Symbol) -> Option<&ValueAndSource> {
        if let Some(frame) = self.functions_stack.current_frame() {
            frame.get(symbol).or_else(|| self.map.get(symbol))
        }
        else {
            self.map.get(symbol)
        }
    }

    pub fn laxist() -> Self {
        let mut map = ModuleSymbolTable::default();
        map.insert(Symbol::from("$"), Value::Expr(0.into()).into());
        SymbolsTable {
            dummy: true,
            case_sensitive: false,
            current_global_label: "".into(),
            ..Default::default()
        }
    }

    pub fn current_seed(&self) -> Option<usize> {
        self.seed_stack.last().copied()
    }

    /// Add a new seed for the @ symbol name resolution (we enter in a repeat)
    pub fn push_seed(&mut self, seed: usize) {
        self.seed_stack.push(seed)
    }

    /// Remove the previous seed for the @ symbol name resolution (<e leave a repeat)
    pub fn pop_seed(&mut self) {
        self.seed_stack.pop();
    }

    /// Symbol is either :
    /// - a global symbol from the current module
    /// - or a fully qualified that represents a module from the start
    #[inline]
    pub fn get_potential_candidates(&self, symbol: Symbol) -> SmallVec<[Symbol; 2]> {
        if symbol.value().starts_with("::") {
            smallvec![symbol.value()[2..].to_owned().into()]
        }
        else if self.namespace_stack.is_empty() {
            smallvec![symbol]
        }
        else {
            let full = symbol.clone();

            let _global = self.namespace_stack.clone();
            let global = self.inject_current_namespace(symbol);

            smallvec![global, full]
        }
    }

    #[inline]
    fn inject_current_namespace<S>(&self, symbol: S) -> Symbol
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let mut global = self.namespace_stack.clone();
        global.push(symbol.into());
        // Precompute capacity for final string: sum of segment lengths + separators dots
        let seg_lens: usize = global.iter().map(|s| s.to_smolstr().len()).sum();
        let separators = if global.is_empty() {
            0
        }
        else {
            global.len() - 1
        };
        let mut acc = String::with_capacity(seg_lens + separators);
        for (i, s) in global.iter().enumerate() {
            acc.push_str(s.to_smolstr().as_str());
            if i + 1 < global.len() {
                acc.push('.');
            }
        }
        acc.into()
    }

    #[inline]
    fn extend_readable_symbol<S>(&self, symbol: S) -> Result<Symbol, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_local_and_patterns_for_symbol(symbol)?;
        let candidates = self.get_potential_candidates(symbol);

        if candidates.len() == 1 || self.map.contains_key(&candidates[0]) {
            Ok(candidates[0].clone())
        }
        else {
            Ok(candidates[1].clone())
        }
    }

    #[inline]
    #[allow(dead_code)]
    fn extend_writable_symbol<S>(&self, symbol: S) -> Result<Symbol, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_local_and_patterns_for_symbol(symbol)?;
        let candidates = self.get_potential_candidates(symbol);

        Ok(candidates[0].clone())
    }

    /// Return the current addres if it is known or return an error
    #[inline]
    pub fn current_address(&self) -> Result<u16, SymbolError> {
        match self.any_value("$")? {
            Some(address) => Ok(address.integer().unwrap() as u16),
            None => Err(SymbolError::UnknownAssemblingAddress)
        }
    }

    /// Update `$` value
    #[inline]
    pub fn set_current_address(&mut self, address: PhysicalAddress) {
        self.map.insert("$".into(), Value::Address(address).into());
    }

    #[inline]
    pub fn set_current_output_address(&mut self, address: PhysicalAddress) {
        self.map.insert("$$".into(), Value::Address(address).into());
    }

    /// Set the given symbol to $ value
    #[inline]
    pub fn set_symbol_to_current_address<S>(&mut self, symbol: S) -> Result<(), SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_local_and_patterns_for_symbol(symbol)?;
        let symbol = self.extend_readable_symbol::<Symbol>(symbol)?;
        self.current_address().map(|val| {
            let value = Value::Expr(val.into());
            let value: ValueAndSource = value.into();

            let frame = if let Some(frame) = self.functions_stack.current_frame_mut() {
                frame
            }
            else {
                self.current_pass_map.insert(symbol.clone(), value.clone());
                self.map.deref_mut()
            };
            frame.insert(symbol, value);
        })
    }

    /// Set the given Value to the given value
    /// Return the previous value if any
    #[inline]
    pub fn set_symbol_to_value<S, V: Into<ValueAndSource>>(
        &mut self,
        symbol: S,
        value: V
    ) -> Result<Option<ValueAndSource>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_local_and_patterns_for_symbol(symbol)?;
        let symbol = self.inject_current_namespace::<Symbol>(symbol);

        let value = value.into();

        let frame = if let Some(frame) = self.functions_stack.current_frame_mut() {
            frame
        }
        else {
            self.current_pass_map.insert(symbol.clone(), value.clone());
            self.map.deref_mut()
        };

        Ok(frame.insert(symbol, value))
    }

    #[inline]
    pub fn update_symbol_to_value<S, V: Into<ValueAndSource>>(
        &mut self,
        symbol: S,
        value: V
    ) -> Result<(), SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_readable_symbol(symbol)?;
        let symbols = self.get_potential_candidates(symbol);
        let symbol = symbols
            .iter()
            .find(|symbol| self.map.contains_key(symbol))
            .unwrap();

        let value = value.into();

        let frame = if let Some(frame) = self.functions_stack.current_frame_mut() {
            frame
        }
        else {
            self.current_pass_map.insert(symbol.clone(), value.clone());
            self.map.deref_mut()
        };

        *(frame.get_mut(symbol).unwrap()) = value;

        Ok(())
    }

    /// Instead of returning the value, return the bank information
    /// logic stolen to rasm
    #[inline]
    pub fn prefixed_value<S>(
        &self,
        prefix: &LabelPrefix,
        key: S
    ) -> Result<Option<u16>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let key = Symbol::from(key);
        let addr = self.address_value::<Symbol>(key)?;
        Ok(addr.map(|v| {
            match prefix {
                LabelPrefix::Bank => match v {
                    PhysicalAddress::Memory(v) => v.bank() as u16,
                    PhysicalAddress::Bank(v) => v.bank() as _,
                    PhysicalAddress::Cpr(v) => v.bloc() as _,
                }
                LabelPrefix::Page => match v {
                    PhysicalAddress::Memory(v) => v.ga_bank() & 0x00ff,
                    PhysicalAddress::Bank(_v) => todo!(),
                    PhysicalAddress::Cpr(_) => todo!(),
                }
                LabelPrefix::Pageset => match v {
                    PhysicalAddress::Memory(v) => v.ga_page() & 0x00ff, // delete 0x7f00
                    PhysicalAddress::Bank(_) => todo!(),
                    PhysicalAddress::Cpr(_) => todo!(),
                }
            }
        } as _))

        // Ok(match prefix {
        // LabelPrefix::Bank => Some(bank as _),
        //
        // LabelPrefix::Page => {
        // if page == 0 {
        // Some(0x7fc0)
        // } else {
        // Some(0x7FC4 + (bank & 3) + ((bank & 31) >> 2) * 8 - 0x100 * (bank >> 5))
        // }
        // }
        //
        // LabelPrefix::Pageset => {
        // if page == 0 {
        // Some(0x7fc0)
        // } else {
        // Some(0x7FC2 + ((bank & 31) >> 2) * 8 - 0x100 * (bank >> 5))
        // }
        // }
        // })
    }

    /// Check if the symbol table contains the expected symbol, whatever is the pass
    #[inline]
    pub fn contains_symbol<S>(&self, symbol: S) -> Result<bool, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str> + Clone
    {
        if let Some(frame) = self.functions_stack.current_frame()
            && frame.contains_key(&symbol.clone().into())
        {
            return Ok(true);
        }

        // `Symbol` wraps a `SmolStr` (inline for short strings), so this and
        // the `.clone()` below are cheap - see `any_value`'s own comment for
        // the `String` round-trip this mirrors it in avoiding.
        let raw_symbol: Symbol = symbol.into();
        let symbol = self.extend_local_and_patterns_for_symbol::<Symbol>(raw_symbol.clone())?;

        let symbols = self.get_potential_candidates(symbol);
        if symbols.iter().any(|symbol| self.map.contains_key(symbol)) {
            return Ok(true);
        }

        if raw_symbol.value().starts_with('@') {
            for seed in self.seed_stack.iter().rev() {
                let seeded_symbol = self.resolve_hidden_seeded_symbol(raw_symbol.value(), *seed);
                if let Some(frame) = self.functions_stack.current_frame()
                    && frame.contains_key(&seeded_symbol)
                {
                    return Ok(true);
                }

                let seeded_candidates = self.get_potential_candidates(seeded_symbol);
                if seeded_candidates
                    .iter()
                    .any(|symbol| self.map.contains_key(symbol))
                {
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    /// Check if the symbol table contains the expected symbol, added during the current pass
    #[inline]
    pub fn symbol_exist_in_current_pass<S>(&self, symbol: S) -> Result<bool, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        // TODO check if there is something to do with functions symbols

        let raw_symbol = symbol.as_ref().to_owned();
        let raw_symbol_for_lookup: Symbol = raw_symbol.as_str().into();
        let symbol = self.extend_local_and_patterns_for_symbol::<Symbol>(raw_symbol_for_lookup)?;
        let symbols = self.get_potential_candidates(symbol);
        if symbols
            .iter()
            .any(|symbol| self.current_pass_map.contains_key(symbol))
        {
            return Ok(true);
        }

        if raw_symbol.starts_with('@') {
            for seed in self.seed_stack.iter().rev() {
                let seeded_symbol = self.resolve_hidden_seeded_symbol(raw_symbol.as_str(), *seed);
                let candidates = self.get_potential_candidates(seeded_symbol);
                if candidates
                    .iter()
                    .any(|symbol| self.current_pass_map.contains_key(symbol))
                {
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    /// Returns the closest Value
    #[inline]
    pub fn closest_symbol<S>(
        &self,
        symbol: S,
        r#for: SymbolFor
    ) -> Result<Option<&str>, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        let symbol = self.extend_local_and_patterns_for_symbol(symbol)?;
        let symbol = self.extend_readable_symbol::<Symbol>(symbol)?;

        let iter = self.map.iter();
        // eventually add the function frame
        let iter: Box<dyn Iterator<Item = (&Symbol, &ValueAndSource)>> =
            if let Some(frame) = self.functions_stack.current_frame() {
                Box::new(frame.iter().chain(iter))
            }
            else {
                Box::new(iter)
            };

        let wanted = |(_k, v): &(&Symbol, &ValueAndSource)| {
            matches!(
                (v.value(), r#for),
                (Value::Expr(_), SymbolFor::Number)
                    | (Value::Expr(_), SymbolFor::Address)
                    | (Value::Address(_), SymbolFor::Address)
                    | (Value::Address(_), SymbolFor::Number)
                    | (Value::Macro(_), SymbolFor::Macro)
                    | (Value::Struct(_), SymbolFor::Struct)
                    | (Value::Counter(_), SymbolFor::Counter)
                    | (_, SymbolFor::Any)
            )
        };
        let symbol = &symbol;
        let distance = |symbol2: &'_ Symbol| {
            let symbol_upper = symbol.value().to_ascii_uppercase();
            let symbol2_upper = symbol2.value().to_ascii_uppercase();
            let levenshtein_distance = strsim::levenshtein(symbol2.value(), symbol.value())
                .min(strsim::levenshtein(&symbol2_upper, &symbol_upper));
            let included = if symbol2_upper.contains(&symbol_upper) {
                0
            }
            else {
                1
            };

            (included, levenshtein_distance)
        };

        // The search is split among the workers of the pool only when it is
        // asked from outside of it. A worker that asks for it may hold a lock
        // (the tokens of a listing are prepared in parallel, each under the
        // lock of the assembler's state): were the search split, a worker in
        // the middle of it could take another job that waits for that lock,
        // never come back to the search, and the lock would never be freed.
        #[cfg(all(not(target_arch = "wasm32"), feature = "rayon"))]
        if cpclib_common::rayon::current_thread_index().is_none() {
            use cpclib_common::itertools::Itertools;
            let data = iter.collect_vec();
            return Ok(data
                .into_par_iter()
                .filter(wanted)
                .map(|(symbol2, _v)| (distance(symbol2), symbol2.value()))
                .min()
                .map(|(_distance, symbol2)| symbol2));
        }

        Ok(iter
            .filter(wanted)
            .map(|(symbol2, _v)| (distance(symbol2), symbol2.value()))
            .min()
            .map(|(_distance, symbol2)| symbol2))
    }

    #[inline]
    pub fn kind<S>(&self, symbol: S) -> Result<&'static str, SymbolError>
    where
        Symbol: From<S>,
        S: AsRef<str>
    {
        Ok(match self.any_value(symbol)?.map(|v| v.value()) {
            Some(Value::Expr(_)) => "number",
            Some(Value::Address(_)) => "address",
            Some(Value::Macro(_)) => "macro",
            Some(Value::Struct(_)) => "struct",
            Some(Value::Counter(_)) => "counter",
            Some(Value::String(_)) => "string",
            None => "any"
        })
    }
}

impl AsRef<SymbolsTable> for SymbolsTable {
    fn as_ref(&self) -> &SymbolsTable {
        self
    }
}

#[cfg(test)]
mod closest_symbol_tests {
    use super::SymbolsTable;
    use crate::ExprResult;
    use crate::symbols::SymbolFor;

    fn table() -> SymbolsTable {
        let mut table = SymbolsTable::default();
        for (value, name) in ["screen", "counter", "count_max", "scroller", "mix"]
            .into_iter()
            .enumerate()
        {
            table
                .set_symbol_to_value(name, ExprResult::from(value as i32))
                .unwrap();
        }
        table
    }

    #[test]
    fn the_closest_symbol_is_found() {
        let table = table();
        let closest = |name: &str| table.closest_symbol(name, SymbolFor::Any).unwrap();
        assert_eq!(closest("countr"), Some("counter"));
        assert_eq!(closest("scrolle"), Some("scroller"));
        assert_eq!(closest("count"), Some("counter"));
        // a name that holds what is asked comes before a nearer spelling ("mix")
        assert_eq!(closest("max"), Some("count_max"));
        assert_eq!(
            SymbolsTable::default()
                .closest_symbol("x", SymbolFor::Macro)
                .unwrap(),
            None
        );
    }

    /// Asked from a worker of the pool, the search is not split among the
    /// workers (the worker may hold a lock that the others wait for: see
    /// `closest_symbol`). It gives the same answers as asked from outside.
    #[cfg(all(not(target_arch = "wasm32"), feature = "rayon"))]
    #[test]
    fn the_closest_symbol_is_the_same_asked_from_a_worker() {
        let table = table();
        let asked = ["countr", "scrolle", "count", "nothing_like_it", "SCREEN"];
        let answers = || {
            asked
                .iter()
                .map(|name| {
                    table
                        .closest_symbol(*name, SymbolFor::Any)
                        .unwrap()
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>()
        };
        let from_outside = answers();
        let pool = cpclib_common::rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let from_a_worker = pool.install(|| {
            assert!(cpclib_common::rayon::current_thread_index().is_some());
            answers()
        });
        assert_eq!(from_a_worker, from_outside);
        assert_eq!(from_outside[0].as_deref(), Some("counter"));
    }
}

#[cfg(test)]
mod identifiers_referenced_in_patterns_tests {
    use super::SymbolsTable;

    #[test]
    fn no_braces_yields_nothing() {
        assert!(SymbolsTable::identifiers_referenced_in_patterns("plain_label").is_empty());
    }

    #[test]
    fn a_bare_identifier_segment_is_found() {
        assert_eq!(
            SymbolsTable::identifiers_referenced_in_patterns("SCROLLER_{i}"),
            vec!["i".to_string()]
        );
    }

    #[test]
    fn an_arithmetic_segment_still_finds_its_identifier() {
        assert_eq!(
            SymbolsTable::identifiers_referenced_in_patterns("label{value+2}"),
            vec!["value".to_string()]
        );
    }

    #[test]
    fn several_segments_all_contribute() {
        assert_eq!(
            SymbolsTable::identifiers_referenced_in_patterns("{a}_mid_{b}"),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn a_numeric_or_char_segment_yields_no_identifier() {
        assert!(SymbolsTable::identifiers_referenced_in_patterns("label{5}").is_empty());
    }

    #[test]
    fn nested_braces_still_find_the_inner_identifier() {
        // `collect_balanced_braced_segments` only returns the outer `{...}`
        // segment for `{{x}+1}` - the inner `{x}` must be found via the
        // recursive fallback, not silently dropped.
        assert_eq!(
            SymbolsTable::identifiers_referenced_in_patterns("label{{x}+1}"),
            vec!["x".to_string()]
        );
    }
}

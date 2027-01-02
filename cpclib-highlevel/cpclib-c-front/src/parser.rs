//! The grammar of C. The types are computed while reading, and the intermediate
//! representation is produced directly: there is no syntax tree.

mod calls;
mod declarators;
mod definitions;
mod expressions;
mod initialisers;
mod statements;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cpclib_c_preproc::{Diagnostic, Kind, Loc, Token, decode_char, decode_string, number};

use crate::build::*;
use crate::eval::{Access, Evaluator, replace_known};
use crate::ir::{
    ArgLoc, BinOp, Call, Callee, Cell, CmpOp, Data, Expr, ExprKind, External, Function, Label,
    Local, Param, Program, Reg, RetLoc, Stmt, Sym, Timer, Width, slot_name
};
use crate::program::{CallSite, FuncInfo, Target, Whole};
use crate::types::*;

type Result<T> = std::result::Result<T, Diagnostic>;

/// What the front end has to ask to others
pub struct FrontOptions {
    /// Whether the assembler gives another meaning to a name
    pub is_reserved: Box<dyn Fn(&str) -> bool>,
    /// Replace by their result the calls whose arguments are known
    pub evaluate: bool
}

impl std::fmt::Debug for FrontOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FrontOptions")
    }
}

/// A name in a scope
#[derive(Clone, Debug)]
enum Entity {
    Typedef(Type),
    Constant(i64),
    /// A `constexpr` number, that is nowhere in memory
    Number {
        value: Expr,
        ty: Type
    },
    Variable {
        address: Expr,
        ty: Type
    },
    Function(Sym)
}

#[derive(Clone, Debug)]
enum Tag {
    Struct(usize),
    Enum
}

#[derive(Default, Debug)]
struct Scope {
    names: HashMap<Rc<str>, Entity>,
    tags: HashMap<Rc<str>, Tag>
}

#[derive(Clone, Debug)]
struct Global {
    c_name: Rc<str>,
    loc: Loc,
    ty: Type,
    at: Option<u16>,
    bank: Option<u8>,
    align: Option<u16>,
    defined: bool,
    initialised: bool,
    cells: Option<Vec<Cell>>
}

impl Global {
    fn data(&self, sym: &Sym, size: u16) -> Data {
        Data {
            sym: sym.clone(),
            c_name: Some(self.c_name.clone()),
            cells: self.cells.clone(),
            size,
            constant: self.ty.never_changes(),
            align: self.align,
            bank: self.bank
        }
    }
}

/// An expression, as C sees it
#[derive(Clone, Debug)]
struct Value {
    ty: Type,
    /// The address when `lvalue`, else the value
    expr: Expr,
    lvalue: bool,
    volatile: bool,
    /// It is `const`
    constant: bool,
    /// The constant 0 is also a null pointer
    zero: bool
}

impl Value {
    fn new(ty: Type, expr: Expr) -> Self {
        Self {
            zero: expr.as_const() == Some(0) && ty.is_integer(),
            ty: ty.plain().clone(),
            expr,
            lvalue: false,
            volatile: false,
            constant: false
        }
    }

    fn lvalue(ty: Type, address: Expr) -> Self {
        Self {
            volatile: ty.is_volatile(),
            constant: ty.is_const(),
            ty: ty.plain().clone(),
            expr: address,
            lvalue: true,
            zero: false
        }
    }

    /// The type of a part of it, which is `const` and `volatile` when the whole is
    fn qualified(&self, ty: Type) -> Type {
        let ty = if self.volatile { ty.volatile() } else { ty };
        if self.constant { ty.constant() } else { ty }
    }
}

struct Loop {
    break_to: Label,
    continue_to: Option<Label>,
    block: usize
}

struct SwitchCases {
    ty: Type,
    cases: Vec<(u32, Label)>,
    default: Option<Label>,
    block: usize
}

struct NamedLabel {
    label: Label,
    defined: bool,
    block: usize,
    loc: Loc
}

/// What a jump cannot enter or leave
#[derive(Clone, Copy, PartialEq)]
enum BlockKind {
    Bare,
    Exact
}

/// The function being read
struct Current {
    name: Sym,
    /// It runs while compiling, when what is `const` has no value yet
    compile_time: bool,
    ret: Type,
    body: Vec<Stmt>,
    locals: Vec<Local>,
    nb_labels: usize,
    loops: Vec<Loop>,
    switches: Vec<SwitchCases>,
    labels: HashMap<Rc<str>, NamedLabel>,
    calls: Vec<CallSite>,
    /// The `__bare_metal` or `__exact` block we are in, 0 for none
    block: usize,
    /// All of them, by number
    blocks: Vec<BlockKind>,
    /// In a `__bare_metal` block
    bare: bool,
    /// The duration of each turn of the loop that comes
    turn: Option<Timer>,
    first_block: Option<Loc>,
    /// Temporaries used by the current statement
    temporaries: usize,
    nb_statics: usize
}

/// Read a BASM file and those it includes, to know the names it uses. What cannot
/// be read is left to BASM.
fn read_assembly(path: &Path, known: &mut Vec<PathBuf>, texts: &mut Vec<String>) {
    if known.iter().any(|p| p == path) {
        return;
    }
    known.push(path.to_owned());
    let Ok(bytes) = fs_err::read(path)
    else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    for line in text.lines() {
        // also after another instruction, or in a condition
        for (at, _) in line.to_ascii_lowercase().match_indices("include") {
            let rest = line[at + "include".len()..].trim_start();
            let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\''))
            else {
                continue;
            };
            let Some(wanted) = rest[1..].split(quote).next()
            else {
                continue;
            };
            let wanted = Path::new(wanted);
            let beside = path.parent().map(|dir| dir.join(wanted));
            if let Some(found) = beside
                .into_iter()
                .chain([wanted.to_owned()])
                .find(|p| p.is_file())
            {
                read_assembly(&found, known, texts);
            }
        }
    }
    texts.push(text);
}

/// All the C files of a program
#[derive(Debug)]
pub struct Front {
    options: FrontOptions,
    structs: Structs,
    functions: Vec<FuncInfo>,
    function_index: HashMap<Sym, usize>,
    globals: HashMap<Sym, Global>,
    global_order: Vec<Sym>,
    data: Vec<Data>,
    strings: HashMap<Vec<u8>, Sym>,
    asm_files: Vec<Rc<str>>,
    asm_texts: Vec<String>,
    /// The names already given in the assembly source
    names: HashSet<Sym>,
    /// The names of the global things of C, by file when they are `static`
    global_names: HashMap<(Option<String>, Rc<str>), Sym>,
    /// The types of the functions whose address is converted to something else
    converted: Vec<Rc<FuncType>>,
    /// What is allowed, and surely a mistake
    warnings: Vec<Diagnostic>
}

impl Front {
    pub fn new(options: FrontOptions) -> Self {
        Self {
            options,
            structs: Structs::default(),
            functions: Vec::new(),
            function_index: HashMap::new(),
            globals: HashMap::new(),
            global_order: Vec::new(),
            data: Vec::new(),
            strings: HashMap::new(),
            asm_files: Vec::new(),
            asm_texts: Vec::new(),
            names: HashSet::new(),
            global_names: HashMap::new(),
            converted: Vec::new(),
            warnings: Vec::new()
        }
    }

    /// Read one C file. `unit` is the prefix of its `static` names.
    pub fn add_unit(&mut self, unit: &str, tokens: &[Token]) -> Result<()> {
        let end = tokens.last().map(|t| t.loc).unwrap_or_default();
        let mut parser = Parser {
            front: self,
            unit: unit.to_owned(),
            tokens,
            pos: 0,
            end: Token {
                kind: Kind::Punct,
                text: "end of file".into(),
                ..tokens.first().cloned().unwrap_or_else(|| empty_token(end))
            },
            scopes: vec![Scope::default()],
            current: None,
            depth: 0,
            designators: false
        };
        parser.end.loc = end;
        while !parser.at_end() {
            parser.external_declaration()?;
        }
        Ok(())
    }

    /// A name that nothing else has, and that is only a name for BASM: `ch` is a
    /// number. It is `wanted` when that is possible.
    fn assembly_name(&mut self, wanted: String) -> Sym {
        let reserved = |name: &str| name != "main" && (self.options.is_reserved)(name);
        let mut name = wanted;
        if reserved(&name) {
            name = format!("user_{name}");
        }
        while self.names.contains(name.as_str()) || reserved(&name) {
            name.push('_');
        }
        let name: Sym = name.into();
        self.names.insert(name.clone());
        name
    }

    /// Check the whole program. Also gives the warnings.
    pub fn finish(mut self) -> Result<(Program, Vec<Diagnostic>)> {
        let mut declared = Vec::new();
        for sym in &self.global_order {
            let global = &self.globals[sym];
            if global.at.is_some() {
                continue;
            }
            if !global.defined {
                declared.push(External {
                    name: sym.clone(),
                    c_name: global.c_name.clone(),
                    loc: global.loc,
                    firmware: false
                });
                continue;
            }
            let size = self.structs.size_of(&global.ty).ok_or_else(|| {
                Diagnostic::new(
                    global.loc,
                    format!("the size of `{}` is not known", global.c_name)
                )
            })?;
            self.data.push(global.data(sym, size));
        }
        Whole {
            functions: self.functions,
            data: self.data,
            declared,
            asm_files: self.asm_files,
            asm_texts: self.asm_texts,
            converted: self.converted,
            warnings: self.warnings
        }
        .finish(self.options.evaluate)
    }
}

fn empty_token(loc: Loc) -> Token {
    Token::synthetic(loc)
}

#[derive(Clone, Default, Debug)]
struct Specifiers {
    typedef: bool,
    is_static: bool,
    is_extern: bool,
    /// Where it is written
    constexpr: Option<Loc>,
    attributes: Attributes
}

struct Parser<'a> {
    front: &'a mut Front,
    unit: String,
    tokens: &'a [Token],
    pos: usize,
    end: Token,
    scopes: Vec<Scope>,
    current: Option<Current>,
    depth: usize,
    /// The initialiser being read has designators
    designators: bool
}

const UNSUPPORTED_TYPES: &[&str] = &["float", "double", "_Complex"];

// ------------------------------------------------------------------ tokens
impl<'a> Parser<'a> {
    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&self.end)
    }

    fn peek_at(&self, n: usize) -> &Token {
        self.tokens.get(self.pos + n).unwrap_or(&self.end)
    }

    fn next(&mut self) -> Token {
        let token = self.peek().clone();
        self.pos += 1;
        token
    }

    fn loc(&self) -> Loc {
        self.peek().loc
    }

    fn is(&self, text: &str) -> bool {
        !self.at_end() && self.peek().is(text)
    }

    fn take(&mut self, text: &str) -> bool {
        let found = self.is(text);
        self.pos += found as usize;
        found
    }

    fn expect(&mut self, text: &str) -> Result<Loc> {
        if self.is(text) {
            return Ok(self.next().loc);
        }
        // a missing `;` is at the end of the previous token
        let loc = if text == ";" && self.pos > 0 {
            self.tokens[self.pos - 1].loc
        }
        else {
            self.loc()
        };
        self.error_at(
            loc,
            format!("`{text}` is expected, not `{}`", self.peek().text)
        )
    }

    fn ident(&mut self) -> Result<Token> {
        if !self.at_end() && self.peek().kind == Kind::Ident && !is_keyword(&self.peek().text) {
            return Ok(self.next());
        }
        self.error(format!("a name is expected, not `{}`", self.peek().text))
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T> {
        self.error_at(self.loc(), message)
    }

    fn error_at<T>(&self, loc: Loc, message: impl Into<String>) -> Result<T> {
        Err(Diagnostic::new(loc, message))
    }

    fn show(&self, ty: &Type) -> String {
        self.front.structs.show(ty)
    }

    fn size_of(&self, ty: &Type, loc: Loc) -> Result<u16> {
        self.front.structs.size_of(ty).ok_or_else(|| {
            Diagnostic::new(loc, format!("the size of `{}` is not known", self.show(ty)))
        })
    }

    // -------------------------------------------------------------- names

    fn lookup(&self, name: &str) -> Option<&Entity> {
        self.scopes.iter().rev().find_map(|s| s.names.get(name))
    }

    fn lookup_tag(&self, name: &str) -> Option<&Tag> {
        self.scopes.iter().rev().find_map(|s| s.tags.get(name))
    }

    fn scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().unwrap()
    }

    fn bind(&mut self, name: &Token, entity: Entity) -> Result<()> {
        let is_global = self.scopes.len() == 1;
        if let Some(previous) = self.scope().names.get(&name.text) {
            let same = match (previous, &entity) {
                (Entity::Typedef(a), Entity::Typedef(b)) => a == b,
                (Entity::Variable { address: a, .. }, Entity::Variable { address: b, .. }) => {
                    is_global || a == b
                },
                (Entity::Function(a), Entity::Function(b)) => a == b,
                _ => false
            };
            if !same {
                return self.error_at(name.loc, format!("`{}` already exists", name.text));
            }
        }
        self.scope().names.insert(name.text.clone(), entity);
        Ok(())
    }

    /// The name of a global thing in the assembly source
    fn global_name(&mut self, name: &str, is_static: bool) -> Sym {
        let key = (is_static.then(|| self.unit.clone()), name.into());
        if let Some(sym) = self.front.global_names.get(&key) {
            return sym.clone();
        }
        let sym = self.front.assembly_name(if is_static {
            format!("{}__{name}", self.unit)
        }
        else {
            name.to_owned()
        });
        self.front.global_names.insert(key, sym.clone());
        sym
    }

    /// Refuse what has too many levels, before the stack does
    fn nested<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        const MAX_DEPTH: usize = 1500;
        if self.depth == MAX_DEPTH {
            return self.error("this is nested too deeply");
        }
        self.depth += 1;
        let result = read(self);
        self.depth -= 1;
        result
    }

    fn cur(&mut self) -> &mut Current {
        self.current.as_mut().expect("in a function")
    }

    fn emit(&mut self, stmt: Stmt) {
        self.cur().body.push(stmt);
    }

    fn new_label(&mut self) -> Label {
        let current = self.cur();
        current.nb_labels += 1;
        current.nb_labels - 1
    }

    fn new_local(&mut self, name: &str, size: u16, volatile: bool) -> Sym {
        let function = self.cur().name.clone();
        let mut sym: Sym = format!("{function}.{name}").into();
        let mut n = 2;
        while self.cur().locals.iter().any(|l| l.sym == sym)
            || (self.front.options.is_reserved)(&sym)
        {
            sym = format!("{function}.{name}_{n}").into();
            n += 1;
        }
        self.cur().locals.push(Local {
            sym: sym.clone(),
            size,
            volatile
        });
        sym
    }

    /// A place to hold something for the time of a statement
    fn temporary(&mut self, width: Width, loc: Loc) -> Result<Expr> {
        if self.current.is_none() {
            return self.error_at(loc, "a constant is expected");
        }
        let current = self.cur();
        let sym: Sym = format!("{}.__tmp{}", current.name, current.temporaries).into();
        current.temporaries += 1;
        let size = width.bytes().max(2);
        // another statement may have used it for something smaller
        match current.locals.iter_mut().find(|l| l.sym == sym) {
            Some(local) => local.size = local.size.max(size),
            None => {
                current.locals.push(Local {
                    sym: sym.clone(),
                    size,
                    volatile: false
                })
            },
        }
        Ok(addr(sym))
    }
}

fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "auto"
            | "break"
            | "case"
            | "char"
            | "const"
            | "constexpr"
            | "continue"
            | "default"
            | "do"
            | "else"
            | "enum"
            | "extern"
            | "for"
            | "goto"
            | "if"
            | "inline"
            | "int"
            | "long"
            | "register"
            | "restrict"
            | "return"
            | "short"
            | "signed"
            | "sizeof"
            | "static"
            | "struct"
            | "switch"
            | "typedef"
            | "union"
            | "unsigned"
            | "void"
            | "volatile"
            | "while"
            | "_Bool"
            | "_Static_assert"
            | "__at"
            | "__align"
            | "__bank"
            | "__bare"
            | "__bare_metal"
            | "__clobbers"
            | "__compile_time"
            | "__exact"
            | "__firmware"
            | "__interrupt"
            | "__nops"
            | "__reg"
            | "__returns"
            | "__wait"
    ) || UNSUPPORTED_TYPES.contains(&name)
}

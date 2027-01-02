//! The grammar of C. The types are computed while reading, and the intermediate
//! representation is produced directly: there is no syntax tree.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cpclib_c_preproc::{Diagnostic, Kind, Loc, Token, decode_char, decode_string, number};

use crate::build::*;
use crate::ir::{
    ArgLoc, BinOp, Call, Callee, Cell, CmpOp, Data, Expr, ExprKind, External, Function, Label,
    Local, Param, Program, Reg, RetLoc, Stmt, Sym, Width, slot_name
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
    Constant(i32),
    Variable { address: Expr, ty: Type },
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

/// An expression, as C sees it
#[derive(Clone, Debug)]
struct Value {
    ty: Type,
    /// The address when `lvalue`, else the value
    expr: Expr,
    lvalue: bool,
    volatile: bool,
    /// The constant 0 is also a null pointer
    zero: bool,
    /// A decimal number that only fits in the `long` of C
    wide: bool
}

impl Value {
    fn new(ty: Type, expr: Expr) -> Self {
        Self {
            zero: expr.as_const() == Some(0) && ty.is_integer(),
            ty: ty.plain().clone(),
            expr,
            lvalue: false,
            volatile: false,
            wide: false
        }
    }

    fn lvalue(ty: Type, address: Expr) -> Self {
        Self {
            volatile: ty.is_volatile(),
            ty: ty.plain().clone(),
            expr: address,
            lvalue: true,
            zero: false,
            wide: false
        }
    }
}

struct Loop {
    break_to: Label,
    continue_to: Option<Label>,
    block: usize
}

struct SwitchCases {
    ty: Type,
    cases: Vec<(u16, Label)>,
    default: Option<Label>,
    block: usize
}

struct NamedLabel {
    label: Label,
    defined: bool,
    block: usize,
    loc: Loc
}

/// The function being read
struct Current {
    name: Sym,
    ret: Type,
    body: Vec<Stmt>,
    locals: Vec<Local>,
    nb_labels: usize,
    loops: Vec<Loop>,
    switches: Vec<SwitchCases>,
    labels: HashMap<Rc<str>, NamedLabel>,
    calls: Vec<CallSite>,
    /// The `__bare_metal` block we are in, 0 for none
    block: usize,
    nb_blocks: usize,
    first_block: Option<Loc>,
    /// Temporaries used by the current statement
    temporaries: usize,
    nb_temporaries: usize,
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
            self.data.push(Data {
                sym: sym.clone(),
                cells: global.cells.clone(),
                size,
                constant: false,
                align: global.align,
                bank: global.bank
            });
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

    /// A word to hold something for the time of a statement
    fn temporary(&mut self, loc: Loc) -> Result<Expr> {
        if self.current.is_none() {
            return self.error_at(loc, "a constant is expected");
        }
        let current = self.cur();
        let sym: Sym = format!("{}.__tmp{}", current.name, current.temporaries).into();
        current.temporaries += 1;
        if current.temporaries > current.nb_temporaries {
            current.nb_temporaries = current.temporaries;
            current.locals.push(Local {
                sym: sym.clone(),
                size: 2,
                volatile: false
            });
        }
        Ok(addr(sym))
    }

    // ------------------------------------------------------- declarations

    fn starts_type(&self, token: &Token) -> bool {
        if token.kind != Kind::Ident {
            return false;
        }
        matches!(
            &*token.text,
            "void"
                | "char"
                | "short"
                | "int"
                | "long"
                | "signed"
                | "unsigned"
                | "_Bool"
                | "struct"
                | "union"
                | "enum"
                | "const"
                | "volatile"
                | "restrict"
                | "typedef"
                | "extern"
                | "static"
                | "register"
                | "auto"
                | "inline"
                | "__firmware"
                | "__bare"
                | "__compile_time"
                | "__interrupt"
                | "__bank"
                | "__align"
        ) || UNSUPPORTED_TYPES.contains(&&*token.text)
            || matches!(self.lookup(&token.text), Some(Entity::Typedef(_)))
    }

    fn specifiers(&mut self) -> Result<(Specifiers, Type)> {
        let start = self.loc();
        let mut specifiers = Specifiers::default();
        let mut ty: Option<Type> = None;
        let mut signed: Option<bool> = None;
        // int, short and char
        let (mut int, mut short, mut char) = (false, false, false);
        let mut volatile = false;
        while !self.at_end() && self.starts_type(&self.peek().clone()) {
            let token = self.peek().clone();
            let is_base = signed.is_some() || int || short || char || ty.is_some();
            match &*token.text {
                "const" | "restrict" | "register" | "auto" => {},
                "volatile" => volatile = true,
                "inline" => specifiers.attributes.inline = true,
                "typedef" => specifiers.typedef = true,
                "extern" => specifiers.is_extern = true,
                "static" => specifiers.is_static = true,
                "__firmware" => specifiers.attributes.firmware = true,
                "__bare" => specifiers.attributes.bare = true,
                "__compile_time" => specifiers.attributes.compile_time = true,
                "__interrupt" => specifiers.attributes.interrupt = true,
                "__bank" | "__align" => {
                    self.pos += 1;
                    self.placement(&token, &mut specifiers.attributes)?;
                    continue;
                },
                "signed" => signed = Some(true),
                "unsigned" => signed = Some(false),
                "int" => int = true,
                "short" => short = true,
                "char" => char = true,
                "long" => {
                    return self.error("`long` is not supported yet: 16 bits is the maximum");
                },
                name if UNSUPPORTED_TYPES.contains(&name) => {
                    return self.error("floating-point types are not supported");
                },
                "void" if !is_base => ty = Some(Type::Void),
                "_Bool" if !is_base => ty = Some(Type::Bool),
                "struct" | "union" if !is_base => {
                    self.pos += 1;
                    ty = Some(self.struct_type(&token)?);
                    continue;
                },
                "enum" if !is_base => {
                    self.pos += 1;
                    self.enum_type(&token)?;
                    ty = Some(INT);
                    continue;
                },
                name => {
                    if is_base {
                        // `T T;` declares a variable named as a type
                        if matches!(self.lookup(name), Some(Entity::Typedef(_))) {
                            break;
                        }
                        return self.error("there is already a type before");
                    }
                    let Some(Entity::Typedef(named)) = self.lookup(name)
                    else {
                        unreachable!("starts_type has checked it");
                    };
                    ty = Some(named.clone());
                }
            }
            self.pos += 1;
        }
        let arithmetic = signed.is_some() || int || short || char;
        let ty = match ty {
            Some(_) if arithmetic => {
                return self.error_at(start, "these types cannot be combined");
            },
            Some(ty) => ty,
            None if !arithmetic => {
                return self.error(format!("a type is expected, not `{}`", self.peek().text));
            },
            None if char && (int || short) => {
                return self.error_at(start, "these types cannot be combined");
            },
            None => {
                Type::Int {
                    bytes: if char { 1 } else { 2 },
                    signed: signed.unwrap_or(!char)
                }
            },
        };
        Ok((specifiers, if volatile { ty.volatile() } else { ty }))
    }

    fn struct_type(&mut self, keyword: &Token) -> Result<Type> {
        let is_union = keyword.is("union");
        let name = if self.peek().kind == Kind::Ident && !self.is("{") {
            Some(self.ident()?)
        }
        else {
            None
        };
        let defines = self.is("{");
        let known = name.as_ref().and_then(|n| {
            if defines {
                self.scopes.last().unwrap().tags.get(&n.text)
            }
            else {
                self.lookup_tag(&n.text)
            }
        });
        let id = match known {
            Some(Tag::Struct(id)) if self.front.structs.0[*id].is_union == is_union => *id,
            Some(_) => {
                return self.error_at(
                    name.unwrap().loc,
                    "this name is already the one of another kind of type"
                );
            },
            None => {
                let id = self.front.structs.0.len();
                self.front.structs.0.push(Struct {
                    name: name
                        .as_ref()
                        .map_or("(anonymous)".into(), |n| n.text.clone()),
                    is_union,
                    members: None,
                    size: 0
                });
                if let Some(name) = &name {
                    self.scope().tags.insert(name.text.clone(), Tag::Struct(id));
                }
                id
            }
        };
        if !defines {
            if name.is_none() {
                return self.error("a name or `{` is expected");
            }
            return Ok(Type::Struct(id));
        }
        if self.front.structs.0[id].members.is_some() {
            return self.error("this type is already defined");
        }
        self.expect("{")?;
        let mut members: Vec<Member> = Vec::new();
        let mut offset: u32 = 0;
        let mut size: u32 = 0;
        while !self.take("}") {
            let (specifiers, base) = self.specifiers()?;
            self.no_attribute(&specifiers.attributes)?;
            loop {
                let (member_name, ty, loc) = if self.is(";") {
                    // only the anonymous structs can have no name
                    if !matches!(base.plain(), Type::Struct(_)) {
                        return self.error("a name is expected");
                    }
                    ("".into(), base.clone(), self.loc())
                }
                else {
                    let (name, ty, attributes) = self.declarator(base.clone())?;
                    self.no_attribute(&attributes)?;
                    let Some(name) = name
                    else {
                        return self.error("a name is expected");
                    };
                    (name.text.clone(), ty, name.loc)
                };
                if self.is(":") {
                    return self.error("bit-fields are not supported");
                }
                if !member_name.is_empty() && members.iter().any(|m| m.name == member_name) {
                    return self.error_at(loc, format!("`{member_name}` already exists"));
                }
                let member_size = self.size_of(&ty, loc)? as u32;
                members.push(Member {
                    name: member_name,
                    ty,
                    offset: offset as u16
                });
                size = size.max(offset + member_size);
                if !is_union {
                    offset += member_size;
                }
                if size > 0xFFFF {
                    return self.error_at(loc, "this type does not fit in the memory");
                }
                if !self.take(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        let definition = &mut self.front.structs.0[id];
        definition.members = Some(members);
        definition.size = size as u16;
        Ok(Type::Struct(id))
    }

    fn enum_type(&mut self, _keyword: &Token) -> Result<()> {
        let name = if self.peek().kind == Kind::Ident && !self.is("{") {
            Some(self.ident()?)
        }
        else {
            None
        };
        if !self.take("{") {
            let Some(name) = name
            else {
                return self.error("a name or `{` is expected");
            };
            return match self.lookup_tag(&name.text) {
                Some(Tag::Enum) => Ok(()),
                _ => self.error_at(name.loc, format!("`enum {}` is not known", name.text))
            };
        }
        if let Some(name) = name {
            self.scope().tags.insert(name.text, Tag::Enum);
        }
        let mut value = 0;
        while !self.take("}") {
            let name = self.ident()?;
            if self.take("=") {
                value = self.constant_expression()?;
            }
            if value > 0xFFFF {
                return self.error_at(name.loc, "16 bits is the maximum: 65535");
            }
            self.bind(&name, Entity::Constant(value))?;
            value += 1;
            if !self.take(",") {
                self.expect("}")?;
                break;
            }
        }
        Ok(())
    }

    /// The name that is declared, its type, and the attributes that follow
    fn declarator(&mut self, base: Type) -> Result<(Option<Token>, Type, Attributes)> {
        let mut ty = base;
        loop {
            if self.take("*") {
                ty = ty.ptr();
            }
            else if self.take("volatile") {
                ty = ty.volatile();
            }
            else if !self.take("const") && !self.take("restrict") {
                break;
            }
        }
        // `(*name)(...)`: what is inside applies to what follows
        let nested = self.is("(") && {
            let next = self.peek_at(1);
            next.is("*") || next.is("(") || (next.kind == Kind::Ident && !self.starts_type(next))
        };
        if nested {
            let inside = self.pos + 1;
            self.skip_parentheses()?;
            let (mut ty, mut attributes) = self.declarator_suffix(ty)?;
            // `void (*vector)(void) __at(0x39)`: this is the place of the pointer
            if let Type::Func(func) = &ty {
                let mut func = (**func).clone();
                attributes.at = func.attributes.at.take();
                attributes.bank = func.attributes.bank.take();
                attributes.align = func.attributes.align.take();
                ty = Type::Func(Rc::new(func));
            }
            let after = self.pos;
            self.pos = inside;
            let (name, ty, inner) = self.nested(|parser| parser.declarator(ty))?;
            self.expect(")")?;
            self.pos = after;
            attributes.add(&inner);
            if let Type::Func(func) = ty {
                // it was only a function between parentheses
                let mut func = (*func).clone();
                func.attributes.add(&attributes);
                return Ok((name, Type::Func(Rc::new(func)), Attributes::default()));
            }
            return Ok((name, ty, attributes));
        }
        let name = if !self.at_end()
            && self.peek().kind == Kind::Ident
            && !is_keyword(&self.peek().text)
        {
            Some(self.next())
        }
        else {
            None
        };
        let (ty, attributes) = self.declarator_suffix(ty)?;
        Ok((name, ty, attributes))
    }

    fn skip_parentheses(&mut self) -> Result<()> {
        let start = self.loc();
        let mut depth = 0;
        loop {
            if self.at_end() {
                return self.error_at(start, "this parenthesis is never closed");
            }
            let token = self.next();
            if token.is("(") {
                depth += 1;
            }
            else if token.is(")") {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
        }
    }

    fn declarator_suffix(&mut self, ty: Type) -> Result<(Type, Attributes)> {
        let loc = self.loc();
        if self.take("[") {
            let len = if self.is("]") {
                None
            }
            else {
                let loc = self.loc();
                let value = self.constant_expression()?;
                match u16::try_from(value) {
                    Ok(len) if len > 0 => Some(len),
                    _ => return self.error_at(loc, "this is not the size of an array")
                }
            };
            self.expect("]")?;
            let (of, attributes) = self.declarator_suffix(ty)?;
            if matches!(of, Type::Func(_) | Type::Void) {
                return self.error_at(loc, format!("no array of `{}` can exist", self.show(&of)));
            }
            return Ok((Type::Array(Rc::new(of), len), attributes));
        }
        if self.is("(") {
            self.pos += 1;
            let params = self.parameters()?;
            if matches!(ty, Type::Array(..) | Type::Func(_)) {
                return self.error_at(loc, "a function cannot return this");
            }
            let ty = ty.plain().clone();
            if matches!(ty, Type::Struct(_)) {
                return self.error_at(
                    loc,
                    "a function cannot return a struct yet: give it a pointer to fill"
                );
            }
            let attributes = self.attributes()?;
            self.check_registers(&params, &attributes, &ty, loc)?;
            let func = FuncType {
                ret: ty,
                params,
                attributes
            };
            return Ok((Type::Func(Rc::new(func)), Attributes::default()));
        }
        let attributes = self.attributes()?;
        Ok((ty, attributes))
    }

    fn check_registers(
        &self,
        params: &[ParamType],
        attributes: &Attributes,
        ret: &Type,
        loc: Loc
    ) -> Result<()> {
        for (i, param) in params.iter().enumerate() {
            let Some(reg) = param.reg
            else {
                continue;
            };
            if reg.width() != param.ty.width() {
                return self.error_at(
                    loc,
                    format!(
                        "`{}` does not have the size of the register `{}`",
                        self.show(&param.ty),
                        reg.name()
                    )
                );
            }
            if params[..i]
                .iter()
                .any(|p| p.reg.is_some_and(|r| r.overlaps(reg)))
            {
                return self.error_at(
                    loc,
                    format!("the register `{}` is used by two arguments", reg.name())
                );
            }
        }
        match attributes.returns {
            Some(_) if *ret == Type::Void => {
                self.error_at(loc, "`void` cannot be returned in a register")
            },
            Some(RetLoc::Reg(reg)) if reg.width() != ret.width() => {
                self.error_at(
                    loc,
                    format!(
                        "`{}` does not have the size of the register `{}`",
                        self.show(ret),
                        reg.name()
                    )
                )
            },
            Some(RetLoc::Carry | RetLoc::Zero) if ret.width() != Width::B => {
                self.error_at(loc, "a flag is returned as a `_Bool` or a `char`")
            },
            _ => Ok(())
        }
    }

    fn parameters(&mut self) -> Result<Vec<ParamType>> {
        let mut params = Vec::new();
        if self.take(")") {
            return Ok(params);
        }
        if self.is("void") && self.peek_at(1).is(")") {
            self.pos += 2;
            return Ok(params);
        }
        loop {
            if self.is("...") {
                return self.error("variadic functions are not supported");
            }
            let loc = self.loc();
            let (specifiers, base) = self.specifiers()?;
            self.no_attribute(&specifiers.attributes)?;
            let (name, ty, attributes) = self.declarator(base)?;
            self.no_attribute(&attributes)?;
            let ty = match ty {
                Type::Array(of, _) => Type::Ptr(of),
                Type::Func(_) => ty.ptr(),
                ref ty if matches!(ty.plain(), Type::Struct(_)) => {
                    return self
                        .error_at(loc, "a struct cannot be an argument yet: give its address");
                },
                Type::Void => return self.error_at(loc, "an argument cannot be `void`"),
                ty => ty
            };
            let mut reg = None;
            if self.take("__reg") {
                self.expect("(")?;
                reg = Some(self.register()?);
                self.expect(")")?;
            }
            params.push(ParamType {
                name: name.map(|n| n.text),
                ty,
                reg
            });
            if self.take(")") {
                return Ok(params);
            }
            self.expect(",")?;
        }
    }

    fn register(&mut self) -> Result<Reg> {
        match Reg::parse(&self.peek().text) {
            Some(reg) => {
                self.pos += 1;
                Ok(reg)
            },
            None => self.error(format!("`{}` is not a register", self.peek().text))
        }
    }

    fn attributes(&mut self) -> Result<Attributes> {
        let mut attributes = Attributes::default();
        loop {
            let token = self.peek().clone();
            if self.at_end() || token.kind != Kind::Ident {
                return Ok(attributes);
            }
            match &*token.text {
                "__firmware" => {
                    self.pos += 1;
                    attributes.firmware = true;
                },
                "__bare" => {
                    self.pos += 1;
                    attributes.bare = true;
                },
                "__compile_time" => {
                    self.pos += 1;
                    attributes.compile_time = true;
                },
                "__interrupt" => {
                    self.pos += 1;
                    attributes.interrupt = true;
                },
                "__bank" | "__align" => {
                    self.pos += 1;
                    self.placement(&token, &mut attributes)?;
                },
                "__at" | "__nops" => {
                    self.pos += 1;
                    self.expect("(")?;
                    let value = self.constant_expression()?;
                    self.expect(")")?;
                    if &*token.text == "__at" {
                        attributes.at = Some(value as u16);
                    }
                    else {
                        attributes.nops = Some(value as u32);
                    }
                },
                "__returns" => {
                    self.pos += 1;
                    self.expect("(")?;
                    attributes.returns = Some(if self.take("carry") {
                        RetLoc::Carry
                    }
                    else if self.take("zero") {
                        RetLoc::Zero
                    }
                    else {
                        RetLoc::Reg(self.register()?)
                    });
                    self.expect(")")?;
                },
                "__clobbers" => {
                    self.pos += 1;
                    self.expect("(")?;
                    while !self.take(")") {
                        let name = self.next();
                        if Reg::parse(&name.text).is_none() && !matches!(&*name.text, "f" | "af") {
                            return self
                                .error_at(name.loc, format!("`{}` is not a register", name.text));
                        }
                        attributes.clobbers.push(name.text);
                        if !self.take(",") {
                            self.expect(")")?;
                            break;
                        }
                    }
                },
                _ => return Ok(attributes)
            }
        }
    }

    /// Where an attribute would not change anything
    fn no_attribute(&self, attributes: &Attributes) -> Result<()> {
        if *attributes != Attributes::default() {
            return self.error("an attribute is for a variable or a function: it cannot be here");
        }
        Ok(())
    }

    /// What follows `__bank` or `__align`
    fn placement(&mut self, token: &Token, attributes: &mut Attributes) -> Result<()> {
        self.expect("(")?;
        let loc = self.loc();
        let value = self.constant_expression()?;
        self.expect(")")?;
        if token.is("__align") {
            match u16::try_from(value) {
                Ok(value) if value.is_power_of_two() && value <= 0x4000 => {
                    attributes.align = Some(value);
                },
                _ => return self.error_at(loc, "a power of two is expected, up to 0x4000")
            }
        }
        else {
            match u8::try_from(value) {
                // the one of the Gate Array that puts a bank in 0x4000-0x7FFF
                Ok(value) if value & 0xC4 == 0xC4 => attributes.bank = Some(value),
                _ => {
                    return self.error_at(
                        loc,
                        "a bank is expected: 0xC4, 0xC5, 0xC6 or 0xC7, and 0xCC to 0xFF for the \
                         memory expansions"
                    );
                }
            }
        }
        Ok(())
    }

    fn type_name(&mut self) -> Result<Type> {
        let (specifiers, base) = self.specifiers()?;
        self.no_attribute(&specifiers.attributes)?;
        let (name, ty, attributes) = self.declarator(base)?;
        self.no_attribute(&attributes)?;
        if let Some(name) = name {
            return self.error_at(name.loc, "only a type is expected");
        }
        Ok(ty)
    }

    /// `_Static_assert(sizeof map == 512, "two pages");`
    fn static_assert(&mut self) -> Result<bool> {
        if !self.take("_Static_assert") {
            return Ok(false);
        }
        self.expect("(")?;
        let loc = self.loc();
        let value = self.constant_expression()?;
        let mut message = "this is false".to_owned();
        if self.take(",") {
            if self.peek().kind != Kind::Str {
                return self.error("a message is expected");
            }
            message = String::from_utf8_lossy(&self.string()?).into_owned();
        }
        self.expect(")")?;
        self.expect(";")?;
        if value == 0 {
            return self.error_at(loc, message);
        }
        Ok(true)
    }

    fn external_declaration(&mut self) -> Result<()> {
        if self.take(";") || self.static_assert()? {
            return Ok(());
        }
        let token = self.peek().clone();
        if token.kind == Kind::IncludeAsm {
            self.pos += 1;
            if !self.front.asm_files.contains(&token.text) {
                self.front.asm_files.push(token.text.clone());
                read_assembly(
                    Path::new(&*token.text),
                    &mut Vec::new(),
                    &mut self.front.asm_texts
                );
            }
            return Ok(());
        }
        if token.kind == Kind::Asm {
            return self.error("`__asm` belongs to a function; see `#include_asm` for a file");
        }
        let (specifiers, base) = self.specifiers()?;
        if self.take(";") {
            return Ok(());
        }
        let mut first = true;
        loop {
            let loc = self.loc();
            let (name, ty, attributes) = self.declarator(base.clone())?;
            let Some(name) = name
            else {
                return self.error_at(loc, "a name is expected");
            };
            if first && self.is("{") {
                let Type::Func(func) = ty
                else {
                    return self.error("only a function can have a body");
                };
                return self.function_definition(name, func, &specifiers);
            }
            first = false;
            self.declaration(&name, ty, &specifiers, attributes)?;
            if self.take(";") {
                return Ok(());
            }
            if !self.is(",") {
                self.expect(";")?;
            }
            self.pos += 1;
        }
    }

    /// Something declared with a given name, here or in a function
    fn declaration(
        &mut self,
        name: &Token,
        ty: Type,
        specifiers: &Specifiers,
        attributes: Attributes
    ) -> Result<()> {
        if specifiers.typedef {
            let ty = match ty {
                Type::Func(func) => {
                    let mut func = (*func).clone();
                    func.attributes.add(&specifiers.attributes);
                    Type::Func(Rc::new(func))
                },
                ty => {
                    self.no_attribute(&specifiers.attributes)?;
                    self.no_attribute(&attributes)?;
                    ty
                }
            };
            return self.bind(name, Entity::Typedef(ty));
        }
        if let Type::Func(func) = ty {
            self.declare_function(name, func, specifiers)?;
            return Ok(());
        }
        let mut attributes = attributes;
        attributes.add(&specifiers.attributes);
        let for_functions = Attributes {
            at: None,
            bank: None,
            align: None,
            ..attributes.clone()
        };
        if for_functions != Attributes::default() {
            return self.error_at(name.loc, "this attribute is for functions");
        }
        if ty == Type::Void {
            return self.error_at(name.loc, "a variable cannot be `void`");
        }
        if self.current.is_some() && !specifiers.is_extern {
            return if specifiers.is_static {
                self.static_local(name, ty, &attributes)
            }
            else if attributes.at.is_some()
                || attributes.bank.is_some()
                || attributes.align.is_some()
            {
                self.error_at(
                    name.loc,
                    "`__at`, `__bank` and `__align` are for global and `static` variables"
                )
            }
            else {
                self.local(name, ty)
            };
        }
        if attributes.at.is_some() && (attributes.bank.is_some() || attributes.align.is_some()) {
            return self.error_at(
                name.loc,
                "`__at` gives its place: `__bank` and `__align` are not for it"
            );
        }
        self.global(name, ty, specifiers, &attributes)
    }

    fn global(
        &mut self,
        name: &Token,
        mut ty: Type,
        specifiers: &Specifiers,
        attributes: &Attributes
    ) -> Result<()> {
        let at = attributes.at;
        // after `static u8 x;`, `extern u8 x;` is the same one
        let known = match self.scopes[0].names.get(&name.text) {
            Some(Entity::Variable { address, .. }) if specifiers.is_extern => {
                match &address.kind {
                    ExprKind::Addr(sym, 0) => Some(sym.clone()),
                    _ => None
                }
            },
            _ => None
        };
        let sym = known.unwrap_or_else(|| self.global_name(&name.text, specifiers.is_static));
        if self.front.function_index.contains_key(&sym) {
            return self.error_at(name.loc, format!("`{}` is already a function", name.text));
        }
        let address = match at {
            Some(at) => constant(Width::W, at as i64),
            None => addr(sym.clone())
        };
        // it is known in its own initialiser
        let bind = |parser: &mut Self, ty: &Type| {
            parser.bind(
                name,
                Entity::Variable {
                    address: address.clone(),
                    ty: ty.clone()
                }
            )
        };
        bind(self, &ty)?;
        let mut cells = None;
        let initialised = self.take("=");
        if initialised {
            if at.is_some() {
                return self.error_at(
                    name.loc,
                    "what is `__at` an address is not written by the compiler: no initial value"
                );
            }
            let (complete, values) = self.constant_initialiser(ty)?;
            ty = complete;
            cells = Some(values);
            bind(self, &ty)?;
        }

        let defined = initialised || !specifiers.is_extern;
        match self.front.globals.get_mut(&sym) {
            Some(known) => {
                let compatible = match (&known.ty, &ty) {
                    (Type::Array(a, None), Type::Array(b, _))
                    | (Type::Array(a, _), Type::Array(b, None)) => a == b,
                    (a, b) => a == b
                };
                if !compatible || known.at != at {
                    let loc = known.loc;
                    return Err(Diagnostic::new(
                        name.loc,
                        format!("`{}` has another type elsewhere", name.text)
                    )
                    .note(loc, "here"));
                }
                if known.initialised && initialised {
                    let loc = known.loc;
                    return Err(Diagnostic::new(
                        name.loc,
                        format!("`{}` already has a value", name.text)
                    )
                    .note(loc, "here"));
                }
                if !matches!(ty, Type::Array(_, None)) {
                    known.ty = ty;
                }
                if let (Some(a), Some(b)) = (known.bank, attributes.bank)
                    && a != b
                {
                    let loc = known.loc;
                    return Err(Diagnostic::new(
                        name.loc,
                        format!("`{}` is in another bank elsewhere", name.text)
                    )
                    .note(loc, "here"));
                }
                known.bank = known.bank.or(attributes.bank);
                known.align = known.align.max(attributes.align);
                known.defined |= defined;
                if initialised {
                    known.initialised = true;
                    known.cells = cells;
                }
            },
            None => {
                self.front.globals.insert(
                    sym.clone(),
                    Global {
                        c_name: name.text.clone(),
                        loc: name.loc,
                        ty,
                        at,
                        bank: attributes.bank,
                        align: attributes.align,
                        defined,
                        initialised,
                        cells
                    }
                );
                self.front.global_order.push(sym.clone());
            }
        }
        // another declaration may have said more
        let ty = self.front.globals[&sym].ty.clone();
        bind(self, &ty)
    }

    fn declare_function(
        &mut self,
        name: &Token,
        func: Rc<FuncType>,
        specifiers: &Specifiers
    ) -> Result<usize> {
        let mut func = (*func).clone();
        func.attributes.add(&specifiers.attributes);
        if func.attributes.align.is_some() {
            return self.error_at(name.loc, "`__align` is for variables");
        }
        if func.attributes.interrupt {
            if !func.params.is_empty() || func.ret != Type::Void {
                return self.error_at(
                    name.loc,
                    "an `__interrupt` function has no argument and no result"
                );
            }
            if func.attributes.bank.is_some() {
                return self.error_at(
                    name.loc,
                    "an `__interrupt` function cannot be in a bank: another one may be there when \
                     it is called"
                );
            }
            // the firmware has its own
            func.attributes.bare = true;
        }
        if func.attributes.bank.is_some() && &*name.text == "main" {
            return self.error_at(name.loc, "`main` cannot be in a bank");
        }
        if func.attributes.compile_time && !(func.params.is_empty() && func.ret == Type::Void) {
            return self.error_at(
                name.loc,
                "a `__compile_time` function has no argument and no result: it writes in global \
                 variables"
            );
        }
        if func.attributes.firmware && func.attributes.bare {
            return self.error_at(name.loc, "it cannot be both `__firmware` and `__bare`");
        }
        // a `static` function may have been declared before
        let known = match self.lookup(&name.text) {
            Some(Entity::Function(sym)) => Some(sym.clone()),
            _ => None
        };
        let sym = known.unwrap_or_else(|| self.global_name(&name.text, specifiers.is_static));
        if self.front.globals.contains_key(&sym) {
            return self.error_at(name.loc, format!("`{}` is already a variable", name.text));
        }
        self.bind(name, Entity::Function(sym.clone()))?;
        if let Some(i) = self.front.function_index.get(&sym).copied() {
            let info = &mut self.front.functions[i];
            if *info.ty != func {
                let loc = info.loc;
                return Err(Diagnostic::new(
                    name.loc,
                    format!("`{}` has another type elsewhere", name.text)
                )
                .note(loc, "here"));
            }
            // the attributes add up
            let known = &info.ty.attributes;
            let new = &mut func.attributes;
            if let (Some(a), Some(b)) = (known.bank, new.bank)
                && a != b
            {
                let loc = info.loc;
                return Err(Diagnostic::new(
                    name.loc,
                    format!("`{}` is in another bank elsewhere", name.text)
                )
                .note(loc, "here"));
            }
            new.add(known);
            if new.firmware && new.bare {
                let loc = info.loc;
                return Err(Diagnostic::new(
                    name.loc,
                    "it cannot be both `__firmware` and `__bare`"
                )
                .note(loc, "here"));
            }
            info.ty = Rc::new(func);
            return Ok(i);
        }
        let i = self.front.functions.len();
        self.front.functions.push(FuncInfo {
            name: sym.clone(),
            c_name: name.text.clone(),
            loc: name.loc,
            ty: Rc::new(func),
            body: None,
            calls: Vec::new(),
            block: None,
            address_used: false,
            shared: false
        });
        self.front.function_index.insert(sym, i);
        Ok(i)
    }

    fn function_definition(
        &mut self,
        name: Token,
        func: Rc<FuncType>,
        specifiers: &Specifiers
    ) -> Result<()> {
        let i = self.declare_function(&name, func.clone(), specifiers)?;
        let info = &self.front.functions[i];
        if info.body.is_some() {
            return Err(
                Diagnostic::new(name.loc, format!("`{}` is already defined", name.text))
                    .note(info.loc, "here")
            );
        }
        let (sym, full) = (info.name.clone(), info.ty.clone());
        if full.attributes.at.is_some()
            || full.attributes.returns.is_some()
            || full.attributes.nops.is_some()
        {
            return self.error_at(
                name.loc,
                "`__at`, `__returns` and `__nops` are for the functions written in assembly"
            );
        }
        self.current = Some(Current {
            name: sym.clone(),
            ret: func.ret.clone(),
            body: Vec::new(),
            locals: Vec::new(),
            nb_labels: 0,
            loops: Vec::new(),
            switches: Vec::new(),
            labels: HashMap::new(),
            calls: Vec::new(),
            block: 0,
            nb_blocks: 0,
            first_block: None,
            temporaries: 0,
            nb_temporaries: 0,
            nb_statics: 0
        });
        self.scopes.push(Scope::default());
        let mut params = Vec::new();
        for (index, (param, arg)) in func.params.iter().zip(func.arguments()).enumerate() {
            let Some(param_name) = &param.name
            else {
                return self.error_at(name.loc, "an argument has no name");
            };
            let width = param.ty.width();
            let size = self.size_of(&param.ty, name.loc)?;
            let var = match arg {
                ArgLoc::Reg(_) => self.new_local(param_name, size, param.ty.is_volatile()),
                ArgLoc::Slot(_) => {
                    let var = slot_name(&sym, index);
                    self.cur().locals.push(Local {
                        sym: var.clone(),
                        size,
                        volatile: param.ty.is_volatile()
                    });
                    var
                }
            };
            let token = Token {
                text: param_name.clone(),
                ..name.clone()
            };
            self.bind(
                &token,
                Entity::Variable {
                    address: addr(var.clone()),
                    ty: param.ty.clone()
                }
            )?;
            params.push(Param { arg, var, width });
        }
        self.expect("{")?;
        self.block_items()?;
        self.scopes.pop();

        let current = self.current.take().unwrap();
        for (label_name, label) in &current.labels {
            if !label.defined {
                return self.error_at(
                    label.loc,
                    format!("the label `{label_name}` does not exist")
                );
            }
        }
        let info = &mut self.front.functions[i];
        info.loc = name.loc;
        info.calls = current.calls;
        info.block = current.first_block;
        info.body = Some(Function {
            name: sym,
            c_name: name.text,
            loc: name.loc,
            params,
            locals: current.locals,
            body: current.body,
            nb_labels: current.nb_labels,
            ret: (func.ret != Type::Void).then(|| func.ret.width()),
            bare: full.attributes.bare,
            reenters: Vec::new(),
            reenters_by_pointer: false,
            // both are known once the whole program is
            bank: None,
            interrupt: None
        });
        Ok(())
    }

    fn local(&mut self, name: &Token, ty: Type) -> Result<()> {
        // `int a[] = {...}`: the size is the one of the value
        let unknown = matches!(ty, Type::Array(_, None));
        if unknown && !self.is("=") {
            return self.error_at(name.loc, "the size of this array is not known");
        }
        let size = if unknown {
            0
        }
        else {
            self.size_of(&ty, name.loc)?
        };
        let sym = self.new_local(&name.text, size, ty.is_volatile());
        let entity = |ty: &Type| {
            Entity::Variable {
                address: addr(sym.clone()),
                ty: ty.clone()
            }
        };
        self.bind(name, entity(&ty))?;
        if !self.take("=") {
            return Ok(());
        }
        if matches!(ty.plain(), Type::Struct(_)) && !self.is("{") {
            let loc = self.loc();
            let value = self.assignment()?;
            let from = self.struct_value(value, &ty, loc)?;
            self.emit(Stmt::Expr(copy(addr(sym), from, size)));
            self.cur().temporaries = 0;
            return Ok(());
        }
        if ty.is_scalar() {
            let braces = self.take("{");
            let loc = self.loc();
            let value = self.assignment()?;
            if braces {
                self.take(",");
                self.expect("}")?;
            }
            let value = self.convert(value, &ty, loc)?;
            self.emit(Stmt::Expr(assign(addr(sym), value)));
            self.cur().temporaries = 0;
            return Ok(());
        }

        // the constants are copied, and the rest is computed
        let mut elements = Vec::new();
        let ty = self.initialiser(ty, &mut elements)?;
        let size = self.size_of(&ty, name.loc)?;
        let current = self.cur();
        current
            .locals
            .iter_mut()
            .find(|l| l.sym == sym)
            .unwrap()
            .size = size;
        if unknown {
            self.scope().names.insert(name.text.clone(), entity(&ty));
        }
        let mut cells = vec![Cell::Byte(0); size as usize];
        let mut computed = Vec::new();
        for (offset, value) in elements {
            // the last one counts when a designator gives two values to an element
            computed.retain(|(other, _)| *other != offset);
            if !place(&mut cells, offset, &value) {
                computed.push((offset, value));
            }
        }
        let current = self.cur();
        current.nb_statics += 1;
        let from = format!("{}__init{}", current.name, current.nb_statics);
        let from = self.front.assembly_name(from);
        self.front.data.push(Data {
            sym: from.clone(),
            cells: Some(cells),
            size,
            constant: true,
            align: None,
            bank: None
        });
        self.emit(Stmt::Copy {
            to: sym.clone(),
            from,
            len: size
        });
        for (offset, value) in computed {
            let address = bin(
                BinOp::Add,
                addr(sym.clone()),
                constant(Width::W, offset as i64)
            );
            self.emit(Stmt::Expr(assign(address, value)));
        }
        self.cur().temporaries = 0;
        Ok(())
    }

    fn static_local(&mut self, name: &Token, mut ty: Type, attributes: &Attributes) -> Result<()> {
        if attributes.at.is_some() {
            return self.error_at(name.loc, "`__at` is for global variables");
        }
        let current = self.cur();
        current.nb_statics += 1;
        let sym = format!("{}__{}_{}", current.name, name.text, current.nb_statics);
        let sym = self.front.assembly_name(sym);
        // it is known in its own initialiser
        let entity = |ty: &Type| {
            Entity::Variable {
                address: addr(sym.clone()),
                ty: ty.clone()
            }
        };
        self.bind(name, entity(&ty))?;
        let cells = if self.take("=") {
            let (complete, cells) = self.constant_initialiser(ty)?;
            ty = complete;
            Some(cells)
        }
        else {
            None
        };
        let size = self.size_of(&ty, name.loc)?;
        self.bind(name, entity(&ty))?;
        self.front.data.push(Data {
            sym,
            cells,
            size,
            constant: false,
            align: attributes.align,
            bank: attributes.bank
        });
        Ok(())
    }

    // ------------------------------------------------------- initialisers

    fn constant_initialiser(&mut self, ty: Type) -> Result<(Type, Vec<Cell>)> {
        let loc = self.loc();
        let mut elements = Vec::new();
        let ty = self.initialiser(ty, &mut elements)?;
        let size = self.size_of(&ty, loc)?;
        let mut cells = vec![Cell::Byte(0); size as usize];
        for (offset, value) in elements {
            if !place(&mut cells, offset, &value) {
                return self.error_at(loc, "the value of a global variable must be constant");
            }
        }
        Ok((ty, cells))
    }

    /// Gives the complete type, and what goes at each offset
    fn initialiser(&mut self, ty: Type, out: &mut Vec<(u16, Expr)>) -> Result<Type> {
        self.designators = false;
        match ty {
            Type::Array(of, None) => {
                let len = self.array_initialiser(&of, None, 0, out)?;
                Ok(Type::Array(of, Some(len)))
            },
            ty => {
                self.initialise(&ty, 0, out)?;
                Ok(ty)
            }
        }
    }

    fn initialise(&mut self, ty: &Type, offset: u16, out: &mut Vec<(u16, Expr)>) -> Result<()> {
        if self.designators && self.is("{") {
            // nothing remains of what this place had before
            let end = offset as usize + self.size_of(ty, self.loc())? as usize;
            out.retain(|(at, _)| !(offset as usize..end).contains(&(*at as usize)));
        }
        match ty.plain() {
            Type::Array(of, len) => {
                self.array_initialiser(of, *len, offset, out)?;
                Ok(())
            },
            Type::Struct(id) => self.struct_initialiser(*id, offset, out),
            _ => {
                let braces = self.take("{");
                let loc = self.loc();
                let value = self.assignment()?;
                let value = self.convert(value, ty, loc)?;
                if braces {
                    self.take(",");
                    self.expect("}")?;
                }
                out.push((offset, value));
                Ok(())
            }
        }
    }

    fn array_initialiser(
        &mut self,
        of: &Type,
        len: Option<u16>,
        offset: u16,
        out: &mut Vec<(u16, Expr)>
    ) -> Result<u16> {
        let is_string = |t: &Token| t.kind == Kind::Str;
        if matches!(of.plain(), Type::Int { bytes: 1, .. })
            && (is_string(self.peek()) || (self.is("{") && is_string(self.peek_at(1))))
        {
            let braces = self.take("{");
            let loc = self.loc();
            let mut bytes = self.string()?;
            if braces {
                self.take(",");
                self.expect("}")?;
            }
            // the final 0 is dropped when there is exactly no room for it
            if len != Some(bytes.len() as u16) {
                bytes.push(0);
            }
            if len.is_some_and(|len| bytes.len() > len as usize) {
                return self.error_at(loc, "this string is too long for the array");
            }
            for (i, byte) in bytes.iter().enumerate() {
                out.push((offset + i as u16, constant(Width::B, *byte as i64)));
            }
            return Ok(len.unwrap_or(bytes.len() as u16));
        }

        let size = self.size_of(of, self.loc())?;
        let braces = self.take("{");
        if !braces && len.is_none() {
            return self.error("`{` is expected");
        }
        let mut index: u16 = 0;
        let mut max: u16 = 0;
        let mut inside = false;
        loop {
            if braces && self.take("}") {
                break;
            }
            if !braces && (Some(index) == len || self.is("}")) {
                break;
            }
            self.check_designated(inside, "[")?;
            let mut designated = false;
            if braces && self.take("[") {
                let loc = self.loc();
                let value = self.constant_expression()?;
                index = match u16::try_from(value) {
                    Ok(i) => i,
                    Err(_) => return self.error_at(loc, "this is not an index")
                };
                self.expect("]")?;
                designated = true;
            }
            if len.is_some_and(|len| index >= len) {
                return self.error("there are more values than the array can hold");
            }
            let Some(at) = size.checked_mul(index).and_then(|n| n.checked_add(offset))
            else {
                return self.error("this array does not fit in the memory");
            };
            inside = designated && !self.is("=");
            if designated {
                let (of, at) = self.designators(of.clone(), at)?;
                self.initialise(&of, at, out)?;
            }
            else {
                self.initialise(of, at, out)?;
            }
            let Some(next) = index.checked_add(1)
            else {
                return self.error("this array does not fit in the memory");
            };
            index = next;
            max = max.max(index);
            if !braces && Some(index) == len {
                break;
            }
            if !self.take(",") {
                if braces {
                    self.expect("}")?;
                }
                break;
            }
        }
        if len.is_none() && max == 0 {
            return self.error("the size of this array is not known");
        }
        Ok(len.unwrap_or(max))
    }

    fn struct_initialiser(
        &mut self,
        id: usize,
        offset: u16,
        out: &mut Vec<(u16, Expr)>
    ) -> Result<()> {
        let loc = self.loc();
        self.size_of(&Type::Struct(id), loc)?;
        let members = self.front.structs.0[id].members.clone().unwrap();
        let is_union = self.front.structs.0[id].is_union;
        let count = if is_union { 1 } else { members.len() };
        let braces = self.take("{");
        let mut index = 0;
        let mut inside = false;
        loop {
            if braces && self.take("}") {
                break;
            }
            if !braces && (index == count || self.is("}")) {
                break;
            }
            self.check_designated(inside, ".")?;
            let mut designated = None;
            if braces && self.take(".") {
                let name = self.ident()?;
                let Some(found) = self.front.structs.member(id, &name.text)
                else {
                    return self.error_at(name.loc, format!("no member is named `{}`", name.text));
                };
                let direct = members.iter().position(|m| m.name == name.text);
                // or it is the one of an anonymous member
                inside = direct.is_none() || !self.is("=");
                index = direct.unwrap_or(index);
                designated = Some(self.designators(found.0, found.1)?);
            }
            let (ty, at) = match designated {
                Some(found) => found,
                None => {
                    match members.get(index).filter(|_| index < count) {
                        Some(member) => (member.ty.clone(), member.offset),
                        None => return self.error("there are more values than members")
                    }
                },
            };
            self.initialise(&ty, offset + at, out)?;
            index += 1;
            if !braces && index == count {
                break;
            }
            if !self.take(",") {
                if braces {
                    self.expect("}")?;
                }
                break;
            }
        }
        Ok(())
    }

    /// What follows the first designator: `.size.x = `, `[2].y = `
    fn designators(&mut self, mut ty: Type, mut at: u16) -> Result<(Type, u16)> {
        self.designators = true;
        loop {
            let loc = self.loc();
            if self.take(".") {
                let name = self.ident()?;
                let found = match ty.plain() {
                    Type::Struct(id) => self.front.structs.member(*id, &name.text),
                    _ => None
                };
                let Some((member, offset)) = found
                else {
                    return self.error_at(name.loc, format!("no member is named `{}`", name.text));
                };
                (ty, at) = (member, at + offset);
            }
            else if self.take("[") {
                let index = self.constant_expression()?;
                self.expect("]")?;
                let Type::Array(of, Some(len)) = ty.plain()
                else {
                    return self.error_at(loc, format!("`{}` is not an array", self.show(&ty)));
                };
                let index = u16::try_from(index).ok().filter(|i| i < len);
                let Some(index) = index
                else {
                    return self.error_at(loc, "this is not an index of this array");
                };
                at += self.size_of(of, loc)? * index;
                ty = (**of).clone();
            }
            else {
                self.expect("=")?;
                return Ok((ty, at));
            }
        }
    }

    /// C goes on from where `.size.x = 1` was, inside `size`: this has to be written
    fn check_designated(&self, inside: bool, designator: &str) -> Result<()> {
        if inside && !self.is(designator) && !self.is("}") {
            return self
                .error("a designator is expected, as the previous one went inside a member");
        }
        Ok(())
    }

    /// Adjacent string literals
    fn string(&mut self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while !self.at_end() && self.peek().kind == Kind::Str {
            bytes.extend(decode_string(&self.next())?);
        }
        Ok(bytes)
    }
}

/// Write a constant in an initialised variable
fn place(cells: &mut [Cell], offset: u16, value: &Expr) -> bool {
    let i = offset as usize;
    // no half of an address stays when something else is written over the other one
    let end = (i + if value.width == Width::B { 1 } else { 2 }).min(cells.len());
    if cells[i] == Cell::AddrHigh {
        cells[i - 1] = Cell::Byte(0);
    }
    if cells.get(end) == Some(&Cell::AddrHigh) {
        cells[end] = Cell::Byte(0);
    }
    match (&value.kind, value.width) {
        (ExprKind::Const(v), Width::B) => cells[i] = Cell::Byte(*v as u8),
        (ExprKind::Const(v), Width::W) => {
            cells[i] = Cell::Byte(*v as u8);
            cells[i + 1] = Cell::Byte((*v >> 8) as u8);
        },
        (ExprKind::Addr(sym, at), _) => {
            cells[i] = Cell::Addr(sym.clone(), *at);
            cells[i + 1] = Cell::AddrHigh;
        },
        _ => return false
    }
    true
}

// -------------------------------------------------------------- statements
impl Parser<'_> {
    /// Up to the `}`
    fn block_items(&mut self) -> Result<()> {
        while !self.take("}") {
            if self.at_end() {
                return self.error("`}` is missing at the end of the file");
            }
            // `name:` is a label even when the name is a type
            let is_declaration = self.starts_type(&self.peek().clone()) && !self.peek_at(1).is(":");
            if is_declaration {
                self.local_declarations()?;
            }
            else if !self.static_assert()? {
                self.statement()?;
            }
        }
        Ok(())
    }

    fn local_declarations(&mut self) -> Result<()> {
        let loc = self.loc();
        self.emit(Stmt::Line(loc));
        let (specifiers, base) = self.specifiers()?;
        if self.take(";") {
            return Ok(());
        }
        loop {
            let loc = self.loc();
            let (name, ty, attributes) = self.declarator(base.clone())?;
            let Some(name) = name
            else {
                return self.error_at(loc, "a name is expected");
            };
            self.declaration(&name, ty, &specifiers, attributes)?;
            if !self.take(",") {
                self.expect(";")?;
                return Ok(());
            }
        }
    }

    fn condition(&mut self) -> Result<Expr> {
        self.expect("(")?;
        let value = self.condition_value()?;
        self.expect(")")?;
        Ok(value)
    }

    fn condition_value(&mut self) -> Result<Expr> {
        let loc = self.loc();
        let value = self.expression()?;
        self.truth_of(value, loc)
    }

    fn truth_of(&mut self, value: Value, loc: Loc) -> Result<Expr> {
        let value = self.rvalue(value, loc)?;
        if !value.ty.is_scalar() {
            return self.error_at(
                loc,
                format!("`{}` is not a condition", self.show(&value.ty))
            );
        }
        Ok(truth(value.expr))
    }

    /// The body of a loop or of a condition, with its own scope
    fn sub_statement(&mut self) -> Result<()> {
        self.scopes.push(Scope::default());
        self.statement()?;
        self.scopes.pop();
        Ok(())
    }

    fn loop_body(&mut self, break_to: Label, continue_to: Label) -> Result<()> {
        let block = self.cur().block;
        self.cur().loops.push(Loop {
            break_to,
            continue_to: Some(continue_to),
            block
        });
        self.sub_statement()?;
        self.cur().loops.pop();
        Ok(())
    }

    fn statement(&mut self) -> Result<()> {
        self.nested(Self::statement_inside)
    }

    fn statement_inside(&mut self) -> Result<()> {
        let token = self.peek().clone();
        let loc = token.loc;
        if self.at_end() {
            return self.error("a statement is expected");
        }
        self.cur().temporaries = 0;
        if token.kind == Kind::IncludeAsm {
            return self.error("`#include_asm` is for a whole file, outside of the functions");
        }
        if token.kind == Kind::Asm {
            self.pos += 1;
            self.take(";");
            self.emit(Stmt::Line(loc));
            self.emit(Stmt::Asm(token.text));
            return Ok(());
        }
        if token.kind == Kind::Ident && self.peek_at(1).is(":") && !is_keyword(&token.text) {
            return self.label(&token);
        }
        if !self.is("{") && !self.is(";") {
            self.emit(Stmt::Line(loc));
        }
        self.pos += 1;
        match &*token.text {
            "{" if token.kind == Kind::Punct => {
                self.scopes.push(Scope::default());
                self.block_items()?;
                self.scopes.pop();
            },
            ";" if token.kind == Kind::Punct => {},
            "if" if token.kind == Kind::Ident => {
                let cond = self.condition()?;
                let (no, end) = (self.new_label(), self.new_label());
                self.emit(Stmt::Branch {
                    cond,
                    when: false,
                    target: no
                });
                self.sub_statement()?;
                if self.take("else") {
                    self.emit(Stmt::Jump(end));
                    self.emit(Stmt::Label(no));
                    self.sub_statement()?;
                }
                else {
                    self.emit(Stmt::Label(no));
                }
                self.emit(Stmt::Label(end));
            },
            "while" if token.kind == Kind::Ident => {
                let cond = self.condition()?;
                let (body, next, end) = (self.new_label(), self.new_label(), self.new_label());
                // the condition is at the end: one jump per iteration
                if cond.as_const().is_none() {
                    self.emit(Stmt::Jump(next));
                }
                else {
                    self.emit(Stmt::Branch {
                        cond: cond.clone(),
                        when: false,
                        target: end
                    });
                }
                self.emit(Stmt::Label(body));
                self.loop_body(end, next)?;
                self.emit(Stmt::Label(next));
                self.emit(Stmt::Line(loc));
                self.emit(Stmt::Branch {
                    cond,
                    when: true,
                    target: body
                });
                self.emit(Stmt::Label(end));
            },
            "do" if token.kind == Kind::Ident => {
                let (body, next, end) = (self.new_label(), self.new_label(), self.new_label());
                self.emit(Stmt::Label(body));
                self.loop_body(end, next)?;
                self.emit(Stmt::Label(next));
                self.expect("while")?;
                self.cur().temporaries = 0;
                let cond = self.condition()?;
                self.expect(";")?;
                self.emit(Stmt::Branch {
                    cond,
                    when: true,
                    target: body
                });
                self.emit(Stmt::Label(end));
            },
            "for" if token.kind == Kind::Ident => self.for_statement(loc)?,
            "switch" if token.kind == Kind::Ident => self.switch_statement()?,
            "case" | "default" if token.kind == Kind::Ident => self.case(&token)?,
            "break" | "continue" if token.kind == Kind::Ident => {
                self.expect(";")?;
                let is_break = &*token.text == "break";
                let block = self.cur().block;
                let target = self.cur().loops.iter().rev().find_map(|l| {
                    if is_break {
                        Some((l.break_to, l.block))
                    }
                    else {
                        l.continue_to.map(|to| (to, l.block))
                    }
                });
                let Some((target, target_block)) = target
                else {
                    return self.error_at(loc, "there is no loop here");
                };
                if target_block != block {
                    return self.error_at(
                        loc,
                        "this leaves a `__bare_metal` block without giving the machine back"
                    );
                }
                self.emit(Stmt::Jump(target));
            },
            "goto" if token.kind == Kind::Ident => {
                let name = self.ident()?;
                self.expect(";")?;
                let label = self.named_label(&name, false)?;
                self.emit(Stmt::Jump(label));
            },
            "return" if token.kind == Kind::Ident => {
                if self.cur().block != 0 {
                    return self.error_at(
                        loc,
                        "this leaves a `__bare_metal` block without giving the machine back"
                    );
                }
                let ret = self.cur().ret.clone();
                if self.take(";") {
                    if ret != Type::Void {
                        return self.error_at(loc, "a value has to be returned");
                    }
                    self.emit(Stmt::Return(None));
                }
                else {
                    let value_loc = self.loc();
                    let value = self.expression()?;
                    if ret == Type::Void {
                        return self.error_at(value_loc, "this function returns nothing");
                    }
                    let value = self.convert(value, &ret, value_loc)?;
                    self.expect(";")?;
                    self.emit(Stmt::Return(Some(value)));
                }
            },
            "__bare_metal" if token.kind == Kind::Ident => {
                if self.cur().block != 0 {
                    return self.error_at(loc, "the machine is already yours here");
                }
                let current = self.cur();
                current.nb_blocks += 1;
                current.block = current.nb_blocks;
                current.first_block.get_or_insert(loc);
                self.emit(Stmt::Takeover);
                if !self.is("{") {
                    return self.error("`{` is expected");
                }
                self.sub_statement()?;
                self.emit(Stmt::Release);
                self.cur().block = 0;
            },
            _ => {
                self.pos -= 1;
                self.expression_statement()?;
                self.expect(";")?;
            }
        }
        Ok(())
    }

    /// What is left of a value nobody uses
    fn for_effects(value: Value) -> Expr {
        if value.lvalue && value.volatile && value.ty.is_scalar() {
            return volatile_load(value.ty.width(), value.expr);
        }
        without_result(value.expr)
    }

    fn expression_statement(&mut self) -> Result<()> {
        self.cur().temporaries = 0;
        let value = self.expression()?;
        let expr = Self::for_effects(value);
        if !expr.is_pure() {
            self.emit(Stmt::Expr(expr));
        }
        Ok(())
    }

    fn for_statement(&mut self, loc: Loc) -> Result<()> {
        self.scopes.push(Scope::default());
        self.expect("(")?;
        if self.starts_type(&self.peek().clone()) {
            self.local_declarations()?;
        }
        else if !self.take(";") {
            self.expression_statement()?;
            self.expect(";")?;
        }
        let (body, next, test, end) = (
            self.new_label(),
            self.new_label(),
            self.new_label(),
            self.new_label()
        );
        self.cur().temporaries = 0;
        let cond = if self.is(";") {
            constant(Width::B, 1)
        }
        else {
            self.condition_value()?
        };
        self.expect(";")?;
        // the last part is read now, and written after the body
        let step_body = std::mem::take(&mut self.cur().body);
        if !self.is(")") {
            self.expression_statement()?;
        }
        let step = std::mem::replace(&mut self.cur().body, step_body);
        self.expect(")")?;

        if cond.as_const().is_none() {
            self.emit(Stmt::Jump(test));
        }
        else {
            self.emit(Stmt::Branch {
                cond: cond.clone(),
                when: false,
                target: end
            });
        }
        self.emit(Stmt::Label(body));
        self.loop_body(end, next)?;
        self.emit(Stmt::Label(next));
        self.emit(Stmt::Line(loc));
        self.cur().body.extend(step);
        self.emit(Stmt::Label(test));
        self.emit(Stmt::Branch {
            cond,
            when: true,
            target: body
        });
        self.emit(Stmt::Label(end));
        self.scopes.pop();
        Ok(())
    }

    fn switch_statement(&mut self) -> Result<()> {
        self.expect("(")?;
        let loc = self.loc();
        let value = self.expression()?;
        let value = self.rvalue(value, loc)?;
        self.expect(")")?;
        if !value.ty.is_integer() {
            return self.error_at(loc, "an integer is expected");
        }
        // compared as bytes when it is one
        let (ty, value) = (value.ty, value.expr);
        let (dispatch, end) = (self.new_label(), self.new_label());
        self.emit(Stmt::Jump(dispatch));
        // the value is computed after the body is read, but before it is run
        let block = self.cur().block;
        self.cur().switches.push(SwitchCases {
            ty,
            cases: Vec::new(),
            default: None,
            block
        });
        self.cur().loops.push(Loop {
            break_to: end,
            continue_to: None,
            block
        });
        self.sub_statement()?;
        self.cur().loops.pop();
        let switch = self.cur().switches.pop().unwrap();
        self.emit(Stmt::Jump(end));
        self.emit(Stmt::Label(dispatch));
        self.emit(Stmt::Switch {
            value,
            cases: switch.cases,
            default: switch.default.unwrap_or(end)
        });
        self.emit(Stmt::Label(end));
        Ok(())
    }

    fn case(&mut self, token: &Token) -> Result<()> {
        let value = if token.is("case") {
            let loc = self.loc();
            Some((self.constant_expression()?, loc))
        }
        else {
            None
        };
        self.expect(":")?;
        let label = self.new_label();
        let block = self.cur().block;
        let Some(switch) = self.cur().switches.last_mut()
        else {
            return self.error_at(token.loc, "there is no `switch` here");
        };
        if switch.block != block {
            return self.error_at(
                token.loc,
                "this enters a `__bare_metal` block without taking the machine"
            );
        }
        match value {
            Some((value, loc)) => {
                let width = switch.ty.width();
                let fits = match &switch.ty {
                    Type::Int {
                        bytes: 1,
                        signed: true
                    } => (-128..128).contains(&value),
                    Type::Int { bytes: 1, .. } | Type::Bool => (0..256).contains(&value),
                    _ => true
                };
                let key = constant(width, value as i64).as_const().unwrap();
                if fits {
                    if switch.cases.iter().any(|(k, _)| *k == key) {
                        return self.error_at(loc, "this case already exists");
                    }
                    switch.cases.push((key, label));
                }
                // else it cannot happen, but the code may still be entered from above
            },
            None => {
                if switch.default.is_some() {
                    return self.error_at(token.loc, "there is already a `default`");
                }
                switch.default = Some(label);
            }
        }
        self.emit(Stmt::Label(label));
        if self.is("}") {
            return Ok(());
        }
        self.statement()
    }

    fn named_label(&mut self, name: &Token, defines: bool) -> Result<Label> {
        let fresh = self.new_label();
        let current = self.cur();
        let block = current.block;
        let known = current
            .labels
            .entry(name.text.clone())
            .or_insert(NamedLabel {
                label: fresh,
                defined: false,
                block,
                loc: name.loc
            });
        let (label, already, other_block) = (known.label, known.defined, known.block != block);
        known.defined |= defines;
        if other_block {
            return self.error_at(
                name.loc,
                "a `goto` cannot enter or leave a `__bare_metal` block"
            );
        }
        if defines && already {
            return self.error_at(
                name.loc,
                format!("the label `{}` already exists", name.text)
            );
        }
        Ok(label)
    }

    fn label(&mut self, name: &Token) -> Result<()> {
        self.pos += 2;
        let label = self.named_label(name, true)?;
        self.emit(Stmt::Label(label));
        if self.is("}") {
            return Ok(());
        }
        self.statement()
    }
}

/// `x++` computes the old value for nobody
fn without_result(expr: Expr) -> Expr {
    match expr.kind {
        ExprKind::Comma(a, b) if b.is_pure() => {
            let mut a = without_result(*a);
            if let ExprKind::Load(from) = &b.kind
                && let ExprKind::Addr(sym, 0) = &from.kind
                && sym.contains(".__tmp")
            {
                forget(&mut a, sym);
            }
            a
        },
        kind => Expr { kind, ..expr }
    }
}

/// Nobody reads `sym`: do not write it
fn forget(e: &mut Expr, sym: &Sym) {
    if let ExprKind::Assign(to, value) = &mut e.kind
        && matches!(&to.kind, ExprKind::Addr(s, 0) if s == sym)
    {
        *e = (**value).clone();
    }
    match &mut e.kind {
        ExprKind::Assign(_, a)
        | ExprKind::ZExt(a)
        | ExprKind::SExt(a)
        | ExprKind::Trunc(a)
        | ExprKind::Bin(_, a, _) => forget(a, sym),
        ExprKind::Comma(_, b) => forget(b, sym),
        _ => {}
    }
}

// ------------------------------------------------------------- expressions
impl Parser<'_> {
    fn constant_expression(&mut self) -> Result<i32> {
        let loc = self.loc();
        let value = self.conditional()?;
        let signed = !matches!(
            value.ty,
            Type::Int {
                bytes: 2,
                signed: false
            }
        );
        match (value.lvalue, value.expr.as_const()) {
            (false, Some(v)) if signed && value.expr.width == Width::W => Ok(v as i16 as i32),
            (false, Some(v)) if value.ty.is_signed() => Ok(v as u8 as i8 as i32),
            (false, Some(v)) => Ok(v as i32),
            _ => self.error_at(loc, "a constant is expected")
        }
    }

    /// The value of something: what is in a variable, the address of an array
    fn rvalue(&mut self, value: Value, loc: Loc) -> Result<Value> {
        match &value.ty {
            Type::Array(of, _) => {
                let of = if value.volatile {
                    Rc::new((**of).clone().volatile())
                }
                else {
                    of.clone()
                };
                Ok(Value::new(Type::Ptr(of), value.expr))
            },
            Type::Func(ty) => {
                // the address of a routine of the firmware is a number: remember who it is
                if ty.attributes.at.is_some() {
                    for f in &mut self.front.functions {
                        f.address_used |= f.ty.attributes.at == ty.attributes.at;
                    }
                }
                let expr = value.expr;
                Ok(Value::new(value.ty.ptr(), expr))
            },
            Type::Struct(_) => {
                self.error_at(
                    loc,
                    "a struct can only be copied to another one: use its members or its address"
                )
            },
            _ if value.lvalue => {
                Ok(Value::new(
                    value.ty.clone(),
                    if value.volatile {
                        volatile_load(value.ty.width(), value.expr)
                    }
                    else {
                        load(value.ty.width(), value.expr)
                    }
                ))
            },
            _ => Ok(value)
        }
    }

    /// A function can then be called by a pointer of another type
    fn note_conversion(&mut self, from: &Type, to: &Type) {
        if let Type::Ptr(function) = from
            && let Type::Func(ty) = &**function
            && from != to
            && *to != Type::Bool
            && !self.front.converted.contains(ty)
        {
            self.front.converted.push(ty.clone());
        }
    }

    fn cast_scalar(&self, expr: Expr, from: &Type, to: &Type) -> Expr {
        if *to == Type::Bool {
            return if *from == Type::Bool {
                expr
            }
            else {
                boolean(expr)
            };
        }
        match to.width() {
            Width::B => trunc(expr),
            Width::W => extend(expr, from.is_signed())
        }
    }

    /// The implicit conversion of an assignment
    fn convert(&mut self, value: Value, to: &Type, loc: Loc) -> Result<Expr> {
        let to = to.plain();
        let value = self.rvalue(value, loc)?;
        let compatible = match (to, &value.ty) {
            (Type::Bool, from) => from.is_scalar(),
            (to, from) if to.is_integer() && from.is_integer() => true,
            (Type::Ptr(a), Type::Ptr(b)) => a == b || **a == Type::Void || **b == Type::Void,
            (Type::Ptr(_), _) => value.zero,
            _ => false
        };
        if !compatible {
            return self.error_at(
                loc,
                format!(
                    "`{}` is expected, not `{}`",
                    self.show(to),
                    self.show(&value.ty)
                )
            );
        }
        self.note_conversion(&value.ty, to);
        if let (Type::Int { bytes: 1, .. }, Width::W, Some(number)) =
            (to, value.expr.width, value.expr.as_const())
            // `~0x80` is a byte whose bits are inverted
            && !matches!(number >> 8, 0 | 0xFF)
        {
            let shown = match value.ty.is_signed() {
                true => number as i16 as i32,
                false => number as i32
            };
            let message = format!(
                "{shown} does not fit in `{}`: {} is kept",
                self.show(to),
                match to.is_signed() {
                    true => number as i8 as i32,
                    false => number as u8 as i32
                }
            );
            self.front.warnings.push(Diagnostic::new(loc, message));
        }
        Ok(self.cast_scalar(value.expr, &value.ty, to))
    }

    /// Small integers are computed as `int`
    fn promote(&self, value: Value) -> Value {
        match value.ty {
            Type::Bool | Type::Int { bytes: 1, .. } => {
                let expr = extend(value.expr, value.ty.is_signed());
                Value::new(INT, expr)
            },
            _ => value
        }
    }

    fn expression(&mut self) -> Result<Value> {
        let mut value = self.assignment()?;
        while self.take(",") {
            let loc = self.loc();
            let next = self.assignment()?;
            let next = if next.ty == Type::Void {
                next
            }
            else {
                self.rvalue(next, loc)?
            };
            value = Value::new(next.ty, comma(Self::for_effects(value), next.expr));
        }
        Ok(value)
    }

    fn assignment(&mut self) -> Result<Value> {
        self.nested(Self::assignment_inside)
    }

    fn assignment_inside(&mut self) -> Result<Value> {
        let loc = self.loc();
        let left = self.conditional()?;
        let token = self.peek().clone();
        if self.at_end() || token.kind != Kind::Punct {
            return Ok(left);
        }
        if token.is("=") {
            self.pos += 1;
            self.check_lvalue(&left, loc)?;
            let value_loc = self.loc();
            let value = self.assignment()?;
            if matches!(left.ty, Type::Struct(_)) {
                let from = self.struct_value(value, &left.ty, value_loc)?;
                let size = self.size_of(&left.ty, loc)?;
                return Ok(Value::lvalue(left.ty, copy(left.expr, from, size)));
            }
            let value = self.convert(value, &left.ty, value_loc)?;
            return Ok(Value::new(left.ty, assign(left.expr, value)));
        }
        let Some(op) = token
            .text
            .strip_suffix('=')
            .filter(|op| {
                matches!(
                    *op,
                    "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "<<" | ">>"
                )
            })
            .map(str::to_owned)
        else {
            return Ok(left);
        };
        self.pos += 1;
        self.check_lvalue(&left, loc)?;
        let value_loc = self.loc();
        let right = self.assignment()?;
        let right = self.rvalue(right, value_loc)?;
        self.update(left, loc, |parser, old| parser.binary(&op, old, right, loc))
    }

    /// The address of a struct to copy
    fn struct_value(&self, value: Value, ty: &Type, loc: Loc) -> Result<Expr> {
        if value.ty != *ty {
            return self.error_at(
                loc,
                format!(
                    "`{}` is expected, not `{}`",
                    self.show(ty),
                    self.show(&value.ty)
                )
            );
        }
        Ok(value.expr)
    }

    /// Replace what is in `target`. Its address is computed once.
    fn update(
        &mut self,
        target: Value,
        loc: Loc,
        new: impl FnOnce(&mut Self, Value) -> Result<Value>
    ) -> Result<Value> {
        let fixed = matches!(target.expr.kind, ExprKind::Addr(..) | ExprKind::Const(_));
        let (before, address) = if fixed {
            (None, target.expr)
        }
        else {
            let tmp = self.temporary(loc)?;
            (Some(assign(tmp.clone(), target.expr)), load(Width::W, tmp))
        };
        let ty = target.ty;
        let mut old = Value::lvalue(ty.clone(), address.clone());
        old.volatile = target.volatile;
        let old = self.rvalue(old, loc)?;
        let value = new(self, old)?;
        let value = self.convert(value, &ty, loc)?;
        let mut expr = assign(address, value);
        if let Some(before) = before {
            expr = comma(before, expr);
        }
        Ok(Value::new(ty, expr))
    }

    fn check_lvalue(&self, value: &Value, loc: Loc) -> Result<()> {
        if !value.lvalue
            || matches!(value.ty, Type::Array(..) | Type::Func(_))
            || matches!(value.expr.kind, ExprKind::Copy { .. })
        {
            return self.error_at(loc, "this cannot be modified");
        }
        Ok(())
    }

    fn conditional(&mut self) -> Result<Value> {
        self.nested(Self::conditional_inside)
    }

    fn conditional_inside(&mut self) -> Result<Value> {
        let loc = self.loc();
        let cond_value = self.binary_expression(0)?;
        if !self.take("?") {
            return Ok(cond_value);
        }
        let condition = self.truth_of(cond_value, loc)?;
        let yes_loc = self.loc();
        let yes = self.expression()?;
        self.expect(":")?;
        let no_loc = self.loc();
        let no = self.conditional()?;
        if yes.ty == Type::Void && no.ty == Type::Void {
            return Ok(Value::new(Type::Void, cond(condition, yes.expr, no.expr)));
        }
        if matches!(yes.ty, Type::Struct(_)) && yes.ty == no.ty {
            // without `lvalue`, as it cannot be modified
            let mut value = Value::new(yes.ty, cond(condition, yes.expr, no.expr));
            value.lvalue = false;
            return Ok(value);
        }
        let yes = self.rvalue(yes, yes_loc)?;
        let no = self.rvalue(no, no_loc)?;
        let ty = match (&yes.ty, &no.ty) {
            (a, b) if a.is_integer() && b.is_integer() => common(a, b),
            // a null pointer has no type of its own
            (Type::Ptr(_), Type::Ptr(_)) if yes.zero => no.ty.clone(),
            (Type::Ptr(_), Type::Ptr(_)) if no.zero => yes.ty.clone(),
            (Type::Ptr(a), Type::Ptr(_)) if **a == Type::Void => yes.ty.clone(),
            (Type::Ptr(_), Type::Ptr(_)) => no.ty.clone(),
            (Type::Ptr(_), _) => yes.ty.clone(),
            _ => no.ty.clone()
        };
        let yes = self.convert(yes, &ty, yes_loc)?;
        let no = self.convert(no, &ty, no_loc)?;
        Ok(Value::new(ty, cond(condition, yes, no)))
    }

    fn binary_expression(&mut self, level: usize) -> Result<Value> {
        const LEVELS: &[&[&str]] = &[
            &["||"],
            &["&&"],
            &["|"],
            &["^"],
            &["&"],
            &["==", "!="],
            &["<", ">", "<=", ">="],
            &["<<", ">>"],
            &["+", "-"],
            &["*", "/", "%"]
        ];
        let Some(operators) = LEVELS.get(level)
        else {
            return self.cast();
        };
        let loc = self.loc();
        let mut left = self.binary_expression(level + 1)?;
        while let Some(op) = operators.iter().find(|op| self.is(op)) {
            let op_loc = self.next().loc;
            let right_loc = self.loc();
            let right = self.binary_expression(level + 1)?;
            if matches!(*op, "&&" | "||") {
                let a = self.truth_of(left, loc)?;
                let b = self.truth_of(right, right_loc)?;
                let result = if *op == "&&" { land(a, b) } else { lor(a, b) };
                left = Value::new(INT, extend(result, false));
                continue;
            }
            let a = self.rvalue(left, loc)?;
            let b = self.rvalue(right, right_loc)?;
            left = self.binary(op, a, b, op_loc)?;
        }
        Ok(left)
    }

    fn binary(&mut self, op: &str, a: Value, b: Value, loc: Loc) -> Result<Value> {
        let bad = |parser: &Self, a: &Value, b: &Value| {
            parser.error_at(
                loc,
                format!(
                    "`{op}` has no meaning between `{}` and `{}`",
                    parser.show(&a.ty),
                    parser.show(&b.ty)
                )
            )
        };
        let compare = match op {
            "==" => Some(CmpOp::Eq),
            "!=" => Some(CmpOp::Ne),
            "<" => Some(CmpOp::Lt),
            "<=" => Some(CmpOp::Le),
            ">" => Some(CmpOp::Gt),
            ">=" => Some(CmpOp::Ge),
            _ => None
        };
        // pointers
        if let Type::Ptr(to) = &a.ty
            && matches!(op, "+" | "-")
            && b.ty.is_integer()
        {
            let size = self.size_of(to, loc)?;
            let index = extend(b.expr, b.ty.is_signed());
            let index = bin(BinOp::Mul, index, constant(Width::W, size as i64));
            let op = if op == "+" { BinOp::Add } else { BinOp::Sub };
            return Ok(Value::new(a.ty.clone(), bin(op, a.expr, index)));
        }
        if matches!(b.ty, Type::Ptr(_)) && op == "+" && a.ty.is_integer() {
            return self.binary(op, b, a, loc);
        }
        if let (Type::Ptr(x), Type::Ptr(y)) = (&a.ty, &b.ty)
            && op == "-"
            && x == y
        {
            let size = self.size_of(x, loc)?;
            let bytes = bin(BinOp::Sub, a.expr, b.expr);
            // the division is exact
            let count = if size.is_power_of_two() {
                bin(
                    BinOp::Shr { signed: true },
                    bytes,
                    constant(Width::B, size.trailing_zeros() as i64)
                )
            }
            else {
                bin(
                    BinOp::Div { signed: true },
                    bytes,
                    constant(Width::W, size as i64)
                )
            };
            return Ok(Value::new(INT, count));
        }
        if let Some(compare) = compare
            && (matches!(a.ty, Type::Ptr(_)) || matches!(b.ty, Type::Ptr(_)))
        {
            let compatible = match (&a.ty, &b.ty) {
                (Type::Ptr(x), Type::Ptr(y)) => x == y || **x == Type::Void || **y == Type::Void,
                _ => a.zero || b.zero
            };
            if !compatible {
                return bad(self, &a, &b);
            }
            let result = cmp(compare, false, extend(a.expr, false), extend(b.expr, false));
            return Ok(Value::new(INT, extend(result, false)));
        }
        if !a.ty.is_integer() || !b.ty.is_integer() {
            return bad(self, &a, &b);
        }

        if matches!(op, "<<" | ">>") {
            let a = self.promote(a);
            let count = trunc(b.expr);
            let op = if op == "<<" {
                BinOp::Shl
            }
            else {
                BinOp::Shr {
                    signed: a.ty.is_signed()
                }
            };
            return Ok(Value::new(a.ty, bin(op, a.expr, count)));
        }
        if compare.is_some() || matches!(op, "/" | "%") {
            for (number, other) in [(&a, &b), (&b, &a)] {
                let other = self.promote(other.clone());
                let positive =
                    fits_u8(&other.expr) || other.expr.as_const().is_some_and(|v| v < 0x8000);
                if number.wide && other.ty.is_signed() && !positive {
                    let number = number.expr.as_const().unwrap_or_default();
                    return self.error_at(
                        loc,
                        format!(
                            "{number} does not fit in an `int`, the type of the other operand: \
                             write `{number}u` to compute without sign"
                        )
                    );
                }
            }
        }
        if let Some(compare) = compare {
            self.warn_useless_comparison(compare, &a, &b, loc);
            self.warn_useless_comparison(compare.swapped(), &b, &a, loc);
        }
        let ty = common(&a.ty, &b.ty);
        let signed = ty.is_signed();
        let x = extend(a.expr, a.ty.is_signed());
        let y = extend(b.expr, b.ty.is_signed());
        if let Some(compare) = compare {
            return Ok(Value::new(INT, extend(cmp(compare, signed, x, y), false)));
        }
        if matches!(op, "/" | "%") && y.as_const() == Some(0) {
            return self.error_at(loc, "division by 0");
        }
        let op = match op {
            "+" => BinOp::Add,
            "-" => BinOp::Sub,
            "*" => BinOp::Mul,
            "/" => BinOp::Div { signed },
            "%" => BinOp::Mod { signed },
            "&" => BinOp::And,
            "|" => BinOp::Or,
            _ => BinOp::Xor
        };
        Ok(Value::new(ty, bin(op, x, y)))
    }

    /// `i < 300` never ends a loop when `i` is a byte
    fn warn_useless_comparison(&mut self, op: CmpOp, byte: &Value, number: &Value, loc: Loc) {
        let (Type::Int { bytes: 1, signed }, ExprKind::Load(_) | ExprKind::Volatile(_)) =
            (&byte.ty, &byte.expr.kind)
        else {
            return;
        };
        let (Some(value), Width::W) = (number.expr.as_const(), number.expr.width)
        else {
            return;
        };
        let (min, max) = if *signed { (-128, 127) } else { (0, 255) };
        let value = match number.ty.is_signed() {
            true => value as i16 as i32,
            // the byte would lose its sign first
            false if *signed => return,
            false => value as i32
        };
        if (min..=max).contains(&value) {
            return;
        }
        let result = match op {
            CmpOp::Eq => false,
            CmpOp::Ne => true,
            CmpOp::Lt | CmpOp::Le => value > max,
            CmpOp::Gt | CmpOp::Ge => value < min
        };
        let message = format!(
            "this is always {result}: `{}` goes from {min} to {max}, and the other operand is {value}",
            self.show(&byte.ty)
        );
        self.front.warnings.push(Diagnostic::new(loc, message));
    }

    fn cast(&mut self) -> Result<Value> {
        self.nested(Self::cast_inside)
    }

    fn cast_inside(&mut self) -> Result<Value> {
        if self.is("(") && self.starts_type(&self.peek_at(1).clone()) {
            let loc = self.loc();
            self.pos += 1;
            let ty = self.type_name()?;
            self.expect(")")?;
            if self.is("{") {
                return self.error("compound literals are not supported");
            }
            let value = self.cast()?;
            if ty == Type::Void {
                return Ok(Value::new(Type::Void, Self::for_effects(value)));
            }
            let value = self.rvalue(value, loc)?;
            if !ty.is_scalar() || !value.ty.is_scalar() {
                return self.error_at(
                    loc,
                    format!(
                        "`{}` cannot be converted to `{}`",
                        self.show(&value.ty),
                        self.show(&ty)
                    )
                );
            }
            self.note_conversion(&value.ty, &ty);
            let null = value.zero && matches!(&ty, Type::Ptr(to) if **to == Type::Void);
            let expr = self.cast_scalar(value.expr, &value.ty, &ty);
            let mut value = Value::new(ty, expr);
            value.zero |= null;
            return Ok(value);
        }
        self.unary()
    }

    fn unary(&mut self) -> Result<Value> {
        let token = self.peek().clone();
        let loc = token.loc;
        if self.at_end() {
            return self.error("an expression is expected");
        }
        if token.is("sizeof") {
            self.pos += 1;
            let ty = if self.is("(") && self.starts_type(&self.peek_at(1).clone()) {
                self.pos += 1;
                let ty = self.type_name()?;
                self.expect(")")?;
                ty
            }
            else {
                // it is not evaluated
                self.unary()?.ty
            };
            let size = self.size_of(&ty, loc)?;
            return Ok(Value::new(UINT, constant(Width::W, size as i64)));
        }
        if token.kind != Kind::Punct {
            return self.postfix();
        }
        match &*token.text {
            "++" | "--" => {
                self.pos += 1;
                let target = self.unary()?;
                self.check_lvalue(&target, loc)?;
                let op = &token.text[..1];
                self.update(target, loc, |parser, old| {
                    parser.binary(op, old, Value::new(INT, constant(Width::W, 1)), loc)
                })
            },
            "&" => {
                self.pos += 1;
                let value = self.cast()?;
                if matches!(value.ty, Type::Func(_)) {
                    return self.rvalue(value, loc);
                }
                if !value.lvalue || matches!(value.expr.kind, ExprKind::Copy { .. }) {
                    return self.error_at(loc, "this has no address");
                }
                let ty = if value.volatile {
                    value.ty.volatile()
                }
                else {
                    value.ty
                };
                Ok(Value::new(ty.ptr(), value.expr))
            },
            "*" => {
                self.pos += 1;
                let value = self.cast()?;
                let value = self.rvalue(value, loc)?;
                self.dereference(value, loc)
            },
            "+" | "-" | "~" => {
                self.pos += 1;
                let value = self.cast()?;
                let value = self.rvalue(value, loc)?;
                if !value.ty.is_integer() {
                    return self.error_at(loc, "an integer is expected");
                }
                let value = self.promote(value);
                if value.wide && token.is("-") {
                    let number = value.expr.as_const().unwrap_or_default();
                    if number != 0x8000 {
                        return self.error_at(
                            loc,
                            format!("-{number} does not fit in 16 bits: -32768 is the minimum")
                        );
                    }
                    return Ok(Value::new(INT, value.expr));
                }
                Ok(Value::new(
                    value.ty,
                    match &*token.text {
                        "+" => value.expr,
                        "-" => neg(value.expr),
                        _ => not(value.expr)
                    }
                ))
            },
            "!" => {
                self.pos += 1;
                let value = self.cast()?;
                let value = self.truth_of(value, loc)?;
                Ok(Value::new(INT, extend(lnot(value), false)))
            },
            _ => self.postfix()
        }
    }

    fn dereference(&mut self, value: Value, loc: Loc) -> Result<Value> {
        let Type::Ptr(to) = &value.ty
        else {
            return self.error_at(loc, format!("`{}` is not a pointer", self.show(&value.ty)));
        };
        match to.plain() {
            Type::Void => self.error_at(loc, "a `void *` has to be converted first"),
            Type::Func(_) => Ok(Value::new((**to).clone(), value.expr)),
            _ => Ok(Value::lvalue((**to).clone(), value.expr))
        }
    }

    fn postfix(&mut self) -> Result<Value> {
        let start = self.peek().clone();
        let mut value = self.primary()?;
        loop {
            let loc = self.loc();
            if self.take("[") {
                let index_loc = self.loc();
                // the elements of a local array are not seen as an address taken:
                // the array does not go out of the function
                let base = self.rvalue(value, loc)?;
                let index = self.expression()?;
                let index = self.rvalue(index, index_loc)?;
                self.expect("]")?;
                let element = self.binary("+", base, index, loc)?;
                value = self.dereference(element, loc)?;
            }
            else if self.take("(") {
                value = self.call(value, start.loc)?;
            }
            else if self.is(".") || self.is("->") {
                let arrow = self.next().is("->");
                let name = self.ident()?;
                if arrow {
                    value = self.rvalue(value, loc)?;
                    value = self.dereference(value, loc)?;
                }
                let Type::Struct(id) = value.ty
                else {
                    return self.error_at(loc, format!("`{}` has no member", self.show(&value.ty)));
                };
                self.size_of(&value.ty, loc)?;
                let Some((ty, offset)) = self.front.structs.member(id, &name.text)
                else {
                    return self.error_at(
                        name.loc,
                        format!("`{}` has no member `{}`", self.show(&value.ty), name.text)
                    );
                };
                let address = bin(BinOp::Add, value.expr, constant(Width::W, offset as i64));
                let volatile = value.volatile;
                value = Value::lvalue(ty, address);
                value.volatile |= volatile;
            }
            else if self.is("++") || self.is("--") {
                let op = self.next().text[..1].to_owned();
                self.check_lvalue(&value, loc)?;
                let ty = value.ty.clone();
                let tmp = self.temporary(loc)?;
                let saved = tmp.clone();
                let updated = self.update(value, loc, |parser, old| {
                    // the old value is kept aside, then used
                    let keep = assign(saved.clone(), old.expr);
                    let old = Value::new(old.ty, keep);
                    parser.binary(&op, old, Value::new(INT, constant(Width::W, 1)), loc)
                })?;
                value = Value::new(
                    ty.clone(),
                    Expr {
                        width: ty.width(),
                        kind: ExprKind::Comma(
                            Box::new(updated.expr),
                            Box::new(load(ty.width(), tmp))
                        )
                    }
                );
            }
            else {
                return Ok(value);
            }
        }
    }

    fn primary(&mut self) -> Result<Value> {
        let token = self.peek().clone();
        if self.at_end() {
            return self.error("an expression is expected");
        }
        match token.kind {
            Kind::Number => {
                self.pos += 1;
                let (value, suffix) = number(&token)?;
                if suffix.contains('l') {
                    return self.error_at(token.loc, "`long` is not supported yet");
                }
                let Ok(value) = u16::try_from(value)
                else {
                    return self.error_at(token.loc, "16 bits is the maximum: 65535");
                };
                let ty = if suffix.contains('u') || value > 0x7FFF {
                    UINT
                }
                else {
                    INT
                };
                let decimal = !token.text.starts_with('0');
                let mut number = Value::new(ty, constant(Width::W, value as i64));
                number.wide = decimal && value > 0x7FFF && !suffix.contains('u');
                Ok(number)
            },
            Kind::Char => {
                self.pos += 1;
                let value = decode_char(&token)?;
                Ok(Value::new(INT, constant(Width::W, value as i64)))
            },
            Kind::Str => {
                let mut bytes = self.string()?;
                bytes.push(0);
                let size = bytes.len() as u16;
                let count = self.front.strings.len();
                let sym = self
                    .front
                    .strings
                    .entry(bytes.clone())
                    .or_insert_with(|| format!("__str{count}").into())
                    .clone();
                if self.front.strings.len() > count {
                    self.front.data.push(Data {
                        sym: sym.clone(),
                        cells: Some(bytes.into_iter().map(Cell::Byte).collect()),
                        size,
                        constant: true,
                        align: None,
                        bank: None
                    });
                }
                Ok(Value::lvalue(
                    Type::Array(Rc::new(U8), Some(size)),
                    addr(sym)
                ))
            },
            Kind::Punct if token.is("(") => {
                self.pos += 1;
                let value = self.expression()?;
                self.expect(")")?;
                Ok(value)
            },
            Kind::Ident if !is_keyword(&token.text) => {
                self.pos += 1;
                match self.lookup(&token.text).cloned() {
                    Some(Entity::Constant(value)) => {
                        let ty = if value > 0x7FFF { UINT } else { INT };
                        Ok(Value::new(ty, constant(Width::W, value as i64)))
                    },
                    Some(Entity::Variable { address, ty }) => Ok(Value::lvalue(ty, address)),
                    Some(Entity::Function(sym)) => {
                        let ty = self.front.functions[self.front.function_index[&sym]]
                            .ty
                            .clone();
                        let address = match ty.attributes.at {
                            Some(at) => constant(Width::W, at as i64),
                            None => addr(sym)
                        };
                        // the calls need the name: see `call`
                        Ok(Value::new(Type::Func(ty), address))
                    },
                    Some(Entity::Typedef(_)) => {
                        self.error_at(token.loc, format!("`{}` is a type", token.text))
                    },
                    None => self.error_at(token.loc, format!("`{}` is not declared", token.text))
                }
            },
            _ => self.error(format!("an expression is expected, not `{}`", token.text))
        }
    }

    fn call(&mut self, callee: Value, loc: Loc) -> Result<Value> {
        let func = match &callee.ty {
            Type::Func(func) => func.clone(),
            Type::Ptr(to) if matches!(**to, Type::Func(_)) => {
                let Type::Func(func) = &**to
                else {
                    unreachable!();
                };
                func.clone()
            },
            other => {
                return self.error_at(loc, format!("`{}` cannot be called", self.show(other)));
            }
        };
        if self.current.is_none() {
            return self.error_at(loc, "a constant is expected");
        }
        if func.attributes.interrupt {
            return self.error_at(
                loc,
                "an `__interrupt` function is only called by the interrupts: see `set_interrupt`"
            );
        }
        let direct = matches!(callee.ty, Type::Func(_))
            .then(|| {
                match &callee.expr.kind {
                    ExprKind::Addr(sym, 0) => Some(sym.clone()),
                    ExprKind::Const(at) => {
                        // the one that is named, or the most careful one of this address
                        let same = |f: &&FuncInfo| f.ty.attributes.at == Some(*at);
                        let functions = &self.front.functions;
                        functions
                            .iter()
                            .filter(same)
                            .find(|f| Rc::ptr_eq(&f.ty, &func))
                            .or_else(|| {
                                functions
                                    .iter()
                                    .filter(same)
                                    .max_by_key(|f| f.ty.attributes.firmware)
                            })
                            .map(|f| f.name.clone())
                    },
                    _ => None
                }
            })
            .flatten();

        let mut values = Vec::new();
        if !self.take(")") {
            loop {
                let arg_loc = self.loc();
                let value = self.assignment()?;
                let Some(param) = func.params.get(values.len())
                else {
                    return self.error_at(
                        arg_loc,
                        format!("{} argument(s) expected, not more", func.params.len())
                    );
                };
                values.push(self.convert(value, &param.ty, arg_loc)?);
                if self.take(")") {
                    break;
                }
                self.expect(",")?;
            }
        }
        if values.len() < func.params.len() {
            return self.error_at(
                loc,
                format!(
                    "{} argument(s) expected, {} given",
                    func.params.len(),
                    values.len()
                )
            );
        }
        let places = func.arguments();
        let target = match &direct {
            Some(name) => Target::Func(name.clone()),
            None => {
                if places.iter().any(|p| matches!(p, ArgLoc::Slot(_))) {
                    return self.error_at(
                        loc,
                        "too many arguments for a call by address: they must fit in the registers"
                    );
                }
                Target::Pointer(func.clone())
            }
        };
        let in_block = self.cur().block != 0;
        let site = self.cur().calls.len();
        self.cur().calls.push(CallSite {
            target,
            loc,
            in_block
        });
        let ret = func.return_location();
        let clobbers = &func.attributes.clobbers;
        let clobbers = (!clobbers.is_empty()).then(|| {
            clobbers
                .iter()
                // only `f` and `af` have no register
                .map(|name| Reg::parse(name).unwrap_or(Reg::A))
                .collect()
        });
        let callee = match (direct, callee.expr.kind) {
            (Some(name), ExprKind::Const(at)) => Callee::At(at, name),
            (Some(name), _) => Callee::Sym(name),
            (None, kind) => {
                let mut expr = Expr {
                    width: Width::W,
                    kind
                };
                if callee.lvalue {
                    expr = load(Width::W, expr);
                }
                Callee::Ptr(Box::new(expr))
            }
        };
        Ok(Value::new(
            func.ret.clone(),
            Expr {
                width: func.ret.width(),
                kind: ExprKind::Call(Box::new(Call {
                    callee,
                    args: values.into_iter().zip(places).collect(),
                    ret,
                    site,
                    clobbers
                }))
            }
        ))
    }
}

/// The type in which two integers are computed
fn common(a: &Type, b: &Type) -> Type {
    if *a == UINT || *b == UINT { UINT } else { INT }
}

fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "auto"
            | "break"
            | "case"
            | "char"
            | "const"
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
            | "__firmware"
            | "__interrupt"
            | "__nops"
            | "__reg"
            | "__returns"
    ) || UNSUPPORTED_TYPES.contains(&name)
}

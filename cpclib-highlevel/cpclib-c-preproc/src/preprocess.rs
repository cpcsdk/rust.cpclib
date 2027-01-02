use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use camino::{Utf8Path, Utf8PathBuf};

use crate::lexer::{decode_char, lex};
use crate::{Diagnostic, Kind, Loc, Sources, Token};

type Result<T> = std::result::Result<T, Diagnostic>;

const MAX_INCLUDE_DEPTH: usize = 64;

/// What the command line says to the preprocessor
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub include_dirs: Vec<Utf8PathBuf>,
    /// `NAME` (1) or `NAME=VALUE`
    pub defines: Vec<String>,
    /// Headers that are not on disc: name and content
    pub embedded: Vec<(&'static str, &'static str)>,
    /// A file whose text is this one, and not the one of the disc: an editor has not saved it
    pub unsaved: Option<(Utf8PathBuf, String)>
}

#[derive(Clone, Debug)]
struct Macro {
    /// `None` for an object-like macro
    params: Option<Vec<Rc<str>>>,
    variadic: bool,
    body: Vec<Token>
}

struct Condition {
    loc: Loc,
    /// The lines are kept
    active: bool,
    /// One of the branches has already been kept
    taken: bool,
    seen_else: bool
}

struct Preprocessor<'a> {
    sources: &'a mut Sources,
    options: &'a Options,
    macros: HashMap<Rc<str>, Macro>,
    once: HashSet<String>,
    warnings: Vec<Diagnostic>,
    out: Vec<Token>,
    depth: usize
}

/// Accents are only found in comments and strings: a file which is not in UTF-8 is
/// one of the old times, in Latin-1
fn read_source(path: &Utf8Path, options: &Options) -> std::io::Result<String> {
    if let Some((unsaved, text)) = &options.unsaved
        && real_name(unsaved.as_str()) == real_name(path.as_str())
    {
        return Ok(text.clone());
    }
    let bytes = fs_err::read(path)?;
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|e| e.as_bytes().iter().map(|b| *b as char).collect());
    Ok(match text.strip_prefix('\u{feff}') {
        Some(text) => text.to_owned(),
        None => text
    })
}

/// `a/../b.h` and `b.h` are the same file
fn real_name(name: &str) -> String {
    Utf8Path::new(name)
        .canonicalize_utf8()
        .map_or_else(|_| name.to_owned(), Utf8PathBuf::into_string)
}

/// Preprocess one C file. Gives its tokens, and the `#warning`s.
pub fn preprocess(
    path: &Utf8Path,
    sources: &mut Sources,
    options: &Options
) -> Result<(Vec<Token>, Vec<Diagnostic>)> {
    let mut pp = Preprocessor {
        sources,
        options,
        macros: HashMap::new(),
        once: HashSet::new(),
        warnings: Vec::new(),
        out: Vec::new(),
        depth: 0
    };

    let mut predefined = String::from("#define __CPC__ 1\n#define __STDC__ 1\n");
    for define in &options.defines {
        let (name, value) = define.split_once('=').unwrap_or((define, "1"));
        predefined.push_str(&format!("#define {name} {value}\n"));
    }
    let file = pp.sources.add("<command line>", predefined);
    pp.file(file)?;

    let text = read_source(path, options).map_err(|e| {
        Diagnostic::new(
            Loc {
                file,
                start: 0,
                end: 0
            },
            e.to_string()
        )
    })?;
    let file = pp.sources.add(path.as_str(), text);
    pp.file(file)?;
    Ok((pp.out, pp.warnings))
}

impl Preprocessor<'_> {
    fn file(&mut self, file: u32) -> Result<()> {
        let tokens = lex(&self.sources.get(file).text.clone(), file);
        let mut conditions: Vec<Condition> = Vec::new();
        let mut pending = Vec::new();
        let mut i = 0;
        while i < tokens.len() {
            let end = tokens[i + 1..]
                .iter()
                .position(|t| t.bol)
                .map_or(tokens.len(), |n| i + 1 + n);
            let line = &tokens[i..end];
            i = end;
            if line[0].is("#") {
                // what precedes only sees the macros defined before it
                let text = std::mem::take(&mut pending);
                self.text(text)?;
                self.directive(line, &mut conditions)?;
            }
            else if conditions.iter().all(|c| c.active) {
                pending.extend_from_slice(line);
            }
        }
        self.text(pending)?;
        match conditions.last() {
            Some(c) => Err(Diagnostic::new(c.loc, "this condition has no `#endif`")),
            None => Ok(())
        }
    }

    fn text(&mut self, tokens: Vec<Token>) -> Result<()> {
        let expanded = self.expand(tokens)?;
        for token in &expanded {
            if let Kind::Bad(message) = token.kind {
                return Err(Diagnostic::new(token.loc, message));
            }
        }
        self.out.extend(expanded);
        Ok(())
    }

    fn directive(&mut self, line: &[Token], conditions: &mut Vec<Condition>) -> Result<()> {
        let Some(name) = line.get(1)
        else {
            return Ok(()); // a lone # is allowed
        };
        let rest = &line[2..];
        let active = conditions.iter().all(|c| c.active);
        let error = |message: &str| Err(Diagnostic::new(name.loc, message));

        match &*name.text {
            "if" | "ifdef" | "ifndef" => {
                let value = active
                    && match &*name.text {
                        "if" => self.condition(rest, name.loc)?,
                        kind => {
                            let macro_name = self.macro_name(rest, name.loc)?;
                            self.macros.contains_key(&macro_name.text) == (kind == "ifdef")
                        }
                    };
                conditions.push(Condition {
                    loc: name.loc,
                    active: value,
                    // in a skipped block, no branch is ever to be kept
                    taken: value || !active,
                    seen_else: false
                });
            },
            "elif" | "else" => {
                let is_else = &*name.text == "else";
                let Some(last) = conditions.last()
                else {
                    return error("there is no `#if` before");
                };
                if last.seen_else {
                    return error("there is already an `#else`");
                }
                let value = !last.taken && (is_else || self.condition(rest, name.loc)?);
                let last = conditions.last_mut().unwrap();
                last.active = value;
                last.taken |= value;
                last.seen_else = is_else;
            },
            "endif" => {
                if conditions.pop().is_none() {
                    return error("there is no `#if` before");
                }
            },
            _ if !active => {},
            "define" => self.define(rest, name.loc)?,
            "undef" => {
                let macro_name = self.macro_name(rest, name.loc)?;
                self.macros.remove(&macro_name.text);
            },
            "include" => self.include(rest, name.loc)?,
            "embed" => self.embed(rest, name)?,
            "include_asm" => {
                let [token] = rest
                else {
                    return error("the name of an assembly file is expected, between quotes");
                };
                if token.kind != Kind::Str {
                    return error("the name of an assembly file is expected, between quotes");
                }
                let wanted = token.text.trim_matches('"').to_owned();
                // the files embedded in BASM are left to BASM
                let path = if wanted.starts_with("inner://") {
                    wanted
                }
                else {
                    self.search(&wanted, token.loc, true)
                        .ok_or_else(|| {
                            Diagnostic::new(token.loc, format!("`{wanted}` cannot be found"))
                        })?
                        // the assembly source may be written anywhere
                        .canonicalize_utf8()
                        .map_err(|e| Diagnostic::new(token.loc, e.to_string()))?
                        .into_string()
                };
                self.out.push(Token {
                    kind: Kind::IncludeAsm,
                    text: path.into(),
                    ..token.clone()
                });
            },
            "error" | "warning" => {
                let message = rest.iter().map(|t| &*t.text).collect::<Vec<_>>().join(" ");
                let diagnostic = Diagnostic::new(name.loc, message);
                if &*name.text == "error" {
                    return Err(diagnostic);
                }
                self.warnings.push(diagnostic);
            },
            "pragma" => {
                if rest.first().is_some_and(|t| t.is("once")) {
                    self.once
                        .insert(real_name(&self.sources.get(name.loc.file).name));
                }
                else {
                    self.warnings
                        .push(Diagnostic::new(name.loc, "unknown pragma, ignored"));
                }
            },
            // the positions shown are always the real ones
            "line" => {},
            _ => return error("unknown directive")
        }
        Ok(())
    }

    fn macro_name<'t>(&self, rest: &'t [Token], loc: Loc) -> Result<&'t Token> {
        match rest.first() {
            Some(t) if t.kind == Kind::Ident && &*t.text != "defined" => Ok(t),
            _ => Err(Diagnostic::new(loc, "the name of a macro is expected"))
        }
    }

    fn define(&mut self, rest: &[Token], loc: Loc) -> Result<()> {
        let name = self.macro_name(rest, loc)?.clone();
        let mut i = 1;
        let mut variadic = false;
        let params = if rest.get(1).is_some_and(|t| t.is("(") && !t.space) {
            let bad = || Diagnostic::new(name.loc, "these macro parameters are not correct");
            let mut params: Vec<Rc<str>> = Vec::new();
            i = 2;
            if rest.get(i).is_some_and(|t| t.is(")")) {
                i += 1;
            }
            else {
                loop {
                    let t = rest.get(i).ok_or_else(bad)?;
                    if t.is("...") {
                        variadic = true;
                        params.push("__VA_ARGS__".into());
                    }
                    else if t.kind == Kind::Ident && !params.contains(&t.text) {
                        params.push(t.text.clone());
                    }
                    else {
                        return Err(bad());
                    }
                    let separator = rest.get(i + 1).ok_or_else(bad)?;
                    i += 2;
                    if separator.is(")") {
                        break;
                    }
                    if !separator.is(",") || variadic {
                        return Err(bad());
                    }
                }
            }
            Some(params)
        }
        else {
            None
        };
        let body = rest[i..].to_vec();
        if body.first().is_some_and(|t| t.is("##")) || body.last().is_some_and(|t| t.is("##")) {
            return Err(Diagnostic::new(
                name.loc,
                "`##` cannot begin or end a macro"
            ));
        }
        if let Some(params) = &params {
            for (i, t) in body.iter().enumerate() {
                if t.is("#") && !body.get(i + 1).is_some_and(|p| params.contains(&p.text)) {
                    return Err(Diagnostic::new(t.loc, "`#` must precede a parameter"));
                }
            }
        }
        if let Some(previous) = self.macros.get(&name.text) {
            let same = previous.params == params
                && previous.body.len() == body.len()
                && previous
                    .body
                    .iter()
                    .zip(&body)
                    .all(|(a, b)| a.text == b.text && a.kind == b.kind);
            if !same {
                self.warnings.push(Diagnostic::new(
                    name.loc,
                    format!("`{}` is defined again with another value", name.text)
                ));
            }
        }
        self.macros.insert(
            name.text,
            Macro {
                params,
                variadic,
                body
            }
        );
        Ok(())
    }

    /// The path of a file: beside the one that wants it (between quotes), then
    /// in the include directories
    fn search(&self, wanted: &str, from: Loc, beside: bool) -> Option<Utf8PathBuf> {
        let here = Utf8Path::new(&self.sources.get(from.file).name)
            .parent()
            .map(Utf8Path::to_path_buf)
            .filter(|_| beside);
        here.iter()
            .chain(&self.options.include_dirs)
            .map(|dir| dir.join(wanted))
            .find(|path| path.is_file())
    }

    fn include(&mut self, rest: &[Token], loc: Loc) -> Result<()> {
        let expanded;
        let mut rest = rest;
        if rest.first().is_some_and(|t| t.kind == Kind::Ident) {
            expanded = self.expand(rest.to_vec())?;
            rest = &expanded;
        }
        let (wanted, quoted) = match rest {
            [t] if t.kind == Kind::Str => (t.text.trim_matches('"').to_owned(), true),
            [open, name @ .., close] if open.is("<") && close.is(">") => {
                (name.iter().map(|t| &*t.text).collect(), false)
            },
            _ => {
                return Err(Diagnostic::new(
                    loc,
                    "`#include` expects \"file.h\" or <file.h>"
                ));
            }
        };
        let (name, text) = match self.search(&wanted, loc, quoted) {
            Some(path) => {
                if self.once.contains(&real_name(path.as_str())) {
                    return Ok(());
                }
                let text = read_source(&path, self.options)
                    .map_err(|e| Diagnostic::new(loc, e.to_string()))?;
                (path.into_string(), Rc::from(text))
            },
            None => {
                let embedded = self
                    .options
                    .embedded
                    .iter()
                    .find(|(name, _)| *name == wanted)
                    .ok_or_else(|| Diagnostic::new(loc, format!("`{wanted}` cannot be found")))?;
                let name = format!("<{wanted}>");
                if self.once.contains(&name) {
                    return Ok(());
                }
                (name, Rc::from(embedded.1))
            }
        };
        if self.depth == MAX_INCLUDE_DEPTH {
            return Err(Diagnostic::new(
                loc,
                "this file includes itself without end"
            ));
        }
        let file = self.sources.add(name, text);
        self.depth += 1;
        self.file(file)?;
        self.depth -= 1;
        Ok(())
    }

    /// `#embed "file"`: its bytes, separated by commas
    fn embed(&mut self, rest: &[Token], name: &Token) -> Result<()> {
        let [token] = rest
        else {
            return Err(Diagnostic::new(
                name.loc,
                "`#embed` expects the name of a file, between quotes"
            ));
        };
        let error = |message| Diagnostic::new(token.loc, message);
        if token.kind != Kind::Str {
            return Err(error(
                "`#embed` expects the name of a file, between quotes".into()
            ));
        }
        let wanted = token.text.trim_matches('"');
        let path = self
            .search(wanted, token.loc, true)
            .ok_or_else(|| error(format!("`{wanted}` cannot be found")))?;
        let bytes = fs_err::read(&path).map_err(|e| error(e.to_string()))?;
        if bytes.len() > 0x10000 {
            return Err(error(format!("`{wanted}` has more than 65536 bytes")));
        }
        let comma: Rc<str> = ",".into();
        let numbers: Vec<Rc<str>> = (0..=255u8).map(|b| b.to_string().into()).collect();
        for (i, byte) in bytes.into_iter().enumerate() {
            if i != 0 {
                self.out.push(Token {
                    kind: Kind::Punct,
                    text: comma.clone(),
                    bol: false,
                    space: false,
                    ..token.clone()
                });
            }
            self.out.push(Token {
                kind: Kind::Number,
                text: numbers[byte as usize].clone(),
                bol: i == 0,
                ..token.clone()
            });
        }
        Ok(())
    }

    // ---------------------------------------------------------- expansion

    fn expand(&self, tokens: Vec<Token>) -> Result<Vec<Token>> {
        let mut input = tokens;
        input.reverse();
        let mut out = Vec::with_capacity(input.len());
        while let Some(token) = input.pop() {
            if token.kind != Kind::Ident || token.hide.contains(&token.text) {
                out.push(token);
                continue;
            }
            let builtin = match &*token.text {
                "__LINE__" => Some((Kind::Number, self.sources.line(token.loc).to_string())),
                "__FILE__" => {
                    let name = &self.sources.get(token.loc.file).name;
                    Some((Kind::Str, format!("\"{}\"", name.replace('\\', "\\\\"))))
                },
                _ => None
            };
            if let Some((kind, text)) = builtin {
                out.push(Token {
                    kind,
                    text: text.into(),
                    ..token
                });
                continue;
            }
            let Some(definition) = self.macros.get(&token.text)
            else {
                out.push(token);
                continue;
            };
            let (args, hide) = match &definition.params {
                None => (Vec::new(), with(&token.hide, &token.text)),
                Some(params) => {
                    if !input.last().is_some_and(|t| t.is("(")) {
                        out.push(token);
                        continue;
                    }
                    input.pop();
                    let (args, close) = arguments(&mut input, &token, definition, params.len())?;
                    let common: Vec<_> = token
                        .hide
                        .iter()
                        .filter(|name| close.hide.contains(name))
                        .cloned()
                        .collect();
                    (args, with(&common, &token.text))
                }
            };
            let mut replaced = self.substitute(definition, &args, &token)?;
            for (i, t) in replaced.iter_mut().enumerate() {
                // errors are shown where the macro is used
                t.loc = token.loc;
                t.bol = i == 0 && token.bol;
                if i == 0 {
                    t.space = token.space;
                }
                let mut names = t.hide.to_vec();
                names.extend(hide.iter().filter(|n| !t.hide.contains(n)).cloned());
                t.hide = names.into();
            }
            input.extend(replaced.into_iter().rev());
        }
        Ok(out)
    }

    fn substitute(
        &self,
        definition: &Macro,
        args: &[Vec<Token>],
        call: &Token
    ) -> Result<Vec<Token>> {
        let body = &definition.body;
        let arg_of = |t: &Token| {
            definition
                .params
                .as_ref()
                .filter(|_| t.kind == Kind::Ident)
                .and_then(|params| params.iter().position(|p| *p == t.text))
                .map(|i| &args[i])
        };
        let mut out: Vec<Token> = Vec::new();
        // `out` does not end by what `##` has to glue, as it was empty
        let mut left_is_empty = false;
        let mut i = 0;
        while i < body.len() {
            let token = &body[i];
            if token.is("##") {
                let next = &body[i + 1];
                let right = arg_of(next).cloned().unwrap_or_else(|| vec![next.clone()]);
                if next.is("__VA_ARGS__") && definition.variadic && body[i - 1].is(",") {
                    // `f(a, ##__VA_ARGS__)`: no comma when nothing follows
                    if right.is_empty() {
                        out.pop();
                    }
                    out.extend(self.expand(right)?);
                    i += 2;
                    continue;
                }
                let mut right = right.into_iter();
                match right.next() {
                    Some(first) if !left_is_empty && !out.is_empty() => {
                        let left = out.pop().unwrap();
                        let glued = format!("{}{}", left.text, first.text);
                        let mut lexed = lex(&glued, 0);
                        if lexed.len() != 1 {
                            return Err(Diagnostic::new(
                                call.loc,
                                format!("`##` gives `{glued}`, which is not one token")
                            ));
                        }
                        out.push(Token {
                            space: left.space,
                            hide: left.hide,
                            ..lexed.remove(0)
                        });
                        out.extend(right);
                    },
                    Some(first) => {
                        out.push(first);
                        out.extend(right);
                        left_is_empty = false;
                    },
                    None => {}
                }
                i += 2;
                continue;
            }
            let glued_after = body.get(i + 1).is_some_and(|t| t.is("##"));
            if token.is("#") && definition.params.is_some() {
                let arg = arg_of(&body[i + 1]).expect("checked by #define");
                out.push(stringify(arg, token));
                left_is_empty = false;
                i += 2;
                continue;
            }
            if let (Kind::Asm, Some(params)) = (&token.kind, &definition.params) {
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    values.push(self.expand(arg.clone())?);
                }
                left_is_empty = false;
                out.push(Token {
                    text: in_assembly(&token.text, params, &values).into(),
                    ..token.clone()
                });
                i += 1;
                continue;
            }
            match arg_of(token) {
                Some(arg) => {
                    let mut arg = if glued_after {
                        arg.clone()
                    }
                    else {
                        self.expand(arg.clone())?
                    };
                    if let Some(first) = arg.first_mut() {
                        first.space = token.space;
                    }
                    left_is_empty = arg.is_empty();
                    out.extend(arg);
                },
                None => {
                    left_is_empty = false;
                    out.push(token.clone());
                }
            }
            i += 1;
        }
        Ok(out)
    }

    // --------------------------------------------------------- conditions

    fn condition(&self, tokens: &[Token], loc: Loc) -> Result<bool> {
        let mut prepared = Vec::new();
        let mut i = 0;
        while i < tokens.len() {
            if !tokens[i].is("defined") {
                prepared.push(tokens[i].clone());
                i += 1;
                continue;
            }
            let parenthesis = tokens.get(i + 1).is_some_and(|t| t.is("("));
            let name = self.macro_name(
                &tokens[(i + 1 + parenthesis as usize).min(tokens.len())..],
                loc
            )?;
            if parenthesis && !tokens.get(i + 3).is_some_and(|t| t.is(")")) {
                return Err(Diagnostic::new(tokens[i].loc, "`)` is missing"));
            }
            let value = self.macros.contains_key(&name.text);
            prepared.push(Token {
                kind: Kind::Number,
                text: if value { "1" } else { "0" }.into(),
                ..tokens[i].clone()
            });
            i += if parenthesis { 4 } else { 2 };
        }
        let tokens = self.expand(prepared)?;
        let mut eval = Evaluator {
            tokens: &tokens,
            pos: 0,
            loc
        };
        let value = eval.ternary()?;
        if eval.pos != tokens.len() {
            return Err(Diagnostic::new(
                tokens[eval.pos].loc,
                "this is not expected in a condition"
            ));
        }
        Ok(value != 0)
    }
}

fn with(names: &[Rc<str>], name: &Rc<str>) -> Rc<[Rc<str>]> {
    names.iter().chain([name]).cloned().collect()
}

/// The arguments of a macro, its `(` having been read. `input` is reversed.
fn arguments(
    input: &mut Vec<Token>,
    call: &Token,
    definition: &Macro,
    expected: usize
) -> Result<(Vec<Vec<Token>>, Token)> {
    let mut args = vec![Vec::new()];
    let mut depth = 0;
    let close = loop {
        let Some(token) = input.pop()
        else {
            return Err(Diagnostic::new(
                call.loc,
                format!("the arguments of `{}` are never closed", call.text)
            ));
        };
        if depth == 0 && token.is(")") {
            break token;
        }
        if depth == 0 && token.is(",") && !(definition.variadic && args.len() == expected) {
            args.push(Vec::new());
            continue;
        }
        if token.is("(") {
            depth += 1;
        }
        if token.is(")") {
            depth -= 1;
        }
        args.last_mut().unwrap().push(Token {
            space: token.space || token.bol,
            bol: false,
            ..token
        });
    };
    if expected == 0 && args.len() == 1 && args[0].is_empty() {
        args.clear();
    }
    if definition.variadic && args.len() + 1 == expected {
        args.push(Vec::new());
    }
    if args.len() != expected {
        return Err(Diagnostic::new(
            call.loc,
            format!(
                "`{}` wants {expected} argument(s), {} given",
                call.text,
                args.len()
            )
        ));
    }
    Ok((args, close))
}

/// The parameters of a macro in its `__asm`. What BASM would not read as a name is left
/// as it is: a string, a hexadecimal number, a local label.
fn in_assembly(asm: &str, params: &[Rc<str>], values: &[Vec<Token>]) -> String {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(asm.len());
    let mut rest = asm;
    let mut in_string = false;
    while let Some(c) = rest.chars().next() {
        let len = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
        let (word, next) = rest.split_at(len.max(c.len_utf8()));
        rest = next;
        in_string ^= c == '"';
        match params.iter().position(|p| **p == *word) {
            Some(i) if !in_string && !out.ends_with(['#', '&', '$', '.', '\'']) => {
                for (i, token) in values[i].iter().enumerate() {
                    if i > 0 && token.space {
                        out.push(' ');
                    }
                    out.push_str(&token.text);
                }
            },
            _ => out.push_str(word)
        }
    }
    out
}

fn stringify(tokens: &[Token], model: &Token) -> Token {
    let mut text = String::from("\"");
    for (i, token) in tokens.iter().enumerate() {
        if i > 0 && token.space {
            text.push(' ');
        }
        for c in token.text.chars() {
            if matches!(token.kind, Kind::Str | Kind::Char) && matches!(c, '"' | '\\') {
                text.push('\\');
            }
            text.push(c);
        }
    }
    text.push('"');
    Token {
        kind: Kind::Str,
        text: text.into(),
        ..model.clone()
    }
}

struct Evaluator<'t> {
    tokens: &'t [Token],
    pos: usize,
    loc: Loc
}

impl Evaluator<'_> {
    fn take(&mut self, text: &str) -> bool {
        let found = self.tokens.get(self.pos).is_some_and(|t| t.is(text));
        self.pos += found as usize;
        found
    }

    fn ternary(&mut self) -> Result<i64> {
        let condition = self.binary(0)?;
        if !self.take("?") {
            return Ok(condition);
        }
        let yes = self.ternary()?;
        if !self.take(":") {
            return Err(Diagnostic::new(self.loc, "`:` is missing"));
        }
        let no = self.ternary()?;
        Ok(if condition != 0 { yes } else { no })
    }

    fn binary(&mut self, level: usize) -> Result<i64> {
        const LEVELS: &[&[&str]] = &[
            &["||"],
            &["&&"],
            &["|"],
            &["^"],
            &["&"],
            &["==", "!="],
            &["<=", ">=", "<", ">"],
            &["<<", ">>"],
            &["+", "-"],
            &["*", "/", "%"]
        ];
        let Some(operators) = LEVELS.get(level)
        else {
            return self.unary();
        };
        let mut a = self.binary(level + 1)?;
        while let Some(op) = operators.iter().find(|op| self.take(op)) {
            let b = self.binary(level + 1)?;
            if matches!(*op, "/" | "%") && b == 0 {
                // `defined(X) && 10 / X` is correct without X
                a = 0;
                continue;
            }
            a = match *op {
                "||" => (a != 0 || b != 0) as i64,
                "&&" => (a != 0 && b != 0) as i64,
                "|" => a | b,
                "^" => a ^ b,
                "&" => a & b,
                "==" => (a == b) as i64,
                "!=" => (a != b) as i64,
                "<=" => (a <= b) as i64,
                ">=" => (a >= b) as i64,
                "<" => (a < b) as i64,
                ">" => (a > b) as i64,
                "<<" => a.wrapping_shl(b as u32),
                ">>" => a.wrapping_shr(b as u32),
                "+" => a.wrapping_add(b),
                "-" => a.wrapping_sub(b),
                "*" => a.wrapping_mul(b),
                "/" => a.wrapping_div(b),
                _ => a.wrapping_rem(b)
            };
        }
        Ok(a)
    }

    fn unary(&mut self) -> Result<i64> {
        if self.take("!") {
            return Ok((self.unary()? == 0) as i64);
        }
        if self.take("-") {
            return Ok(self.unary()?.wrapping_neg());
        }
        if self.take("~") {
            return Ok(!self.unary()?);
        }
        if self.take("+") {
            return self.unary();
        }
        if self.take("(") {
            let value = self.ternary()?;
            if !self.take(")") {
                return Err(Diagnostic::new(self.loc, "`)` is missing"));
            }
            return Ok(value);
        }
        let Some(token) = self.tokens.get(self.pos)
        else {
            return Err(Diagnostic::new(
                self.loc,
                "a value is missing in this condition"
            ));
        };
        self.pos += 1;
        match token.kind {
            Kind::Number => number(token).map(|(value, _)| value as i64),
            Kind::Char => decode_char(token).map(i64::from),
            // what is not a macro is 0
            Kind::Ident => Ok(0),
            _ => {
                Err(Diagnostic::new(
                    token.loc,
                    "this is not expected in a condition"
                ))
            },
        }
    }
}

/// The value of an integer, and its suffix in lower case
pub fn number(token: &Token) -> Result<(u64, String)> {
    let text = token.text.to_ascii_lowercase();
    let (radix, digits) = if let Some(digits) = text.strip_prefix("0x") {
        (16, digits)
    }
    else if let Some(digits) = text.strip_prefix("0b") {
        (2, digits)
    }
    else if text.len() > 1 && text.starts_with('0') && text.as_bytes()[1].is_ascii_digit() {
        (8, &text[1..])
    }
    else {
        (10, &text[..])
    };
    let end = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    let (digits, suffix) = digits.split_at(end);
    if suffix.starts_with('.') || (radix == 10 && suffix.starts_with('e')) {
        return Err(Diagnostic::new(
            token.loc,
            "floating-point numbers are not supported"
        ));
    }
    if !matches!(suffix, "" | "u" | "l" | "ul" | "lu" | "ll" | "ull") {
        return Err(Diagnostic::new(token.loc, "this is not a number"));
    }
    u64::from_str_radix(digits, radix)
        .map(|value| (value, suffix.to_owned()))
        .map_err(|_| Diagnostic::new(token.loc, "this is not a number"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::to_text;

    fn with(source: &str, options: &Options) -> std::result::Result<String, String> {
        let mut options = options.clone();
        let source: &'static str = source.to_owned().leak();
        options.embedded.push(("source.h", source));
        let dir = std::env::temp_dir();
        let main = camino::Utf8PathBuf::from_path_buf(dir)
            .unwrap()
            .join(format!("cpcc-preproc-{}-{:x}.c", std::process::id(), {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::hash::DefaultHasher::new();
                source.hash(&mut hasher);
                hasher.finish()
            }));
        fs_err::write(&main, "#include <source.h>\n").unwrap();
        let result = preprocess(&main, &mut Sources::default(), &options);
        fs_err::remove_file(&main).unwrap();
        result
            .map(|(tokens, _)| {
                to_text(&tokens)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .map_err(|e| e.message)
    }

    fn text(source: &str) -> String {
        with(source, &Options::default()).unwrap()
    }

    #[test]
    fn a_macro_is_not_expanded_in_itself() {
        // C standard, 6.10.3.4
        assert_eq!(
            text("#define f(a) a*g\n#define g(a) f(a)\nf(2)(9)"),
            "2*9*g"
        );
        assert_eq!(text("#define x x y\nx"), "x y");
    }

    #[test]
    fn strings_and_gluing() {
        assert_eq!(
            text("#define s(x) #x\n#define e(x) s(x)\n#define N 3\ns(N) e(N) s(\"a\\n\")"),
            r#""3" "3" "\"a\\n\"""#.replacen("3", "N", 1)
        );
        assert_eq!(
            text("#define t(x,y,z) x ## y ## z\nt(1,2,3) t(,4,5) t(6,,7) t(,,)"),
            "123 45 67"
        );
        assert_eq!(text("#define a(x) v ## x\n#define b 1\na(b)"), "vb");
    }

    #[test]
    fn arguments() {
        assert_eq!(
            text("#define f(a, ...) a|__VA_ARGS__\nf((1,2),3,4)"),
            "(1,2)|3,4"
        );
        assert_eq!(text("#define f() x\nf() f ()\nf"), "x x f");
        assert!(with("#define f(a, b) a\nf(1)", &Options::default()).is_err());
        assert!(with("#define f(a) a\nf(1", &Options::default()).is_err());
    }

    #[test]
    fn comma_before_no_argument() {
        assert_eq!(
            text(
                "#define TWO 2\n#define f(a, ...) g(a, ##__VA_ARGS__)\nf(1) f(1, TWO) f(1, 2, (3, 4))"
            ),
            "g(1) g(1, 2) g(1, 2, (3, 4))"
        );
    }

    #[test]
    fn parameters_in_the_assembly() {
        assert_eq!(
            text(
                "#define RED 3\n#define ink(n, e) __asm ld a,n : ld hl,e+#e : db \"n\" : jr .n : an: __endasm\n\
                 ink(RED, (t + 1))"
            ),
            "__asm ld a,3 : ld hl,(t + 1)+#e : db \"n\" : jr .n : an: __endasm"
        );
        // without parameters, nothing is read
        assert_eq!(
            text("#define n 3\n#define nop __asm ld a,n __endasm\nnop"),
            "__asm ld a,n __endasm"
        );
    }

    #[test]
    fn pragma_once_knows_the_file_and_not_its_path() {
        let dir = Utf8PathBuf::from_path_buf(std::env::temp_dir())
            .unwrap()
            .join(format!("cpcc-once-{}", std::process::id()));
        fs_err::create_dir_all(dir.join("sub")).unwrap();
        for (name, content) in [
            ("x.h", "#pragma once\nx"),
            ("sub/y.h", "#include \"../x.h\"\ny"),
            (
                "main.c",
                "#include \"x.h\"\n#include \"sub/y.h\"\n#include \"sub/../x.h\"\nmain"
            )
        ] {
            fs_err::write(dir.join(name), content).unwrap();
        }
        let result = preprocess(
            &dir.join("main.c"),
            &mut Sources::default(),
            &Options::default()
        );
        fs_err::remove_dir_all(&dir).unwrap();
        let words: Vec<String> = result
            .unwrap()
            .0
            .iter()
            .map(|t| t.text.to_string())
            .collect();
        assert_eq!(words, ["x", "y", "main"]);
    }

    #[test]
    fn conditions() {
        let options = Options {
            defines: vec!["A".into(), "B=5".into()],
            ..Default::default()
        };
        assert_eq!(
            with(
                "#if A && B > 4 && !defined C && UNKNOWN == 0\nyes\n#else\nno\n#endif",
                &options
            ),
            Ok("yes".into())
        );
        assert_eq!(
            text("#if 0\n#if 1\na\n#else\nb\n#endif\n#elif 1\nc\n#elif 1\nd\n#endif"),
            "c"
        );
        assert!(with("#else", &Options::default()).is_err());
        assert!(with("#if 1\n#else\n#else\n#endif", &Options::default()).is_err());
    }
}

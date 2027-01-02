//! The full names of the symbols, as basm writes them in its symbols file.
//!
//! A definition is rarely written with its full name: `.loop` below `draw` in
//! the module `gfx` is `gfx.draw.loop` for the rest of the program, for a
//! symbols file, and so for a debugger. The rules, all of them checked against
//! what basm exports:
//!
//! - a label, an `EQU`, a macro or a module takes the modules it is in, those
//!   of the `INCLUDE`s that lead to its file comprised (`INCLUDE` inside a
//!   `MODULE`, or with a `NAMESPACE`);
//! - a local label takes the modules it is in, then the last global label,
//!   even one of before the module;
//! - a label made by a macro takes the modules of the *call*, not those of the
//!   macro;
//! - a variable (`=`) and a function are never in a module, but a local
//!   variable still takes the last global label;
//! - `::name` is out of any module.

use std::collections::{HashMap, HashSet};
use std::ops;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use cpclib_asm::assembler::Env;
use cpclib_asm::assembler::r#macro::{Expandable, MacroWithArgs};
use cpclib_asm::parser::obtained::{LocatedExpr, LocatedListing, LocatedToken, MayHaveSpan};
use cpclib_tokens::ListingElement;
use cpclib_tokens::macro_segment::tokenize_macro_body;
use cpclib_tokens::symbols::ValueMacro;
use rayon::prelude::*;
use tower_lsp::lsp_types::*;

use super::AssemblyAnalyzer;
use super::parse::disabled_parser_warning_categories;
use super::token::{
    Definition, classify_definition, flatten_listing, global_label_scopes, module_body_end_line,
    scope_containing
};
use crate::common::document::Document;

/// How deep macros calling macros are followed.
const MAX_MACRO_DEPTH: usize = 8;

/// How many modules deep a file can be included: what stops files that include
/// each other inside a module.
const MAX_INCLUDE_DEPTH: usize = 16;

/// A definition with its full name.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NamedDefinition {
    pub name: String,
    pub kind: SymbolKind,
    /// Of the name, as it is written.
    pub range: Range
}

/// The definitions of a program, and the file each is in.
pub(crate) type ProgramDefinitions = Vec<(Url, NamedDefinition)>;

/// The last programs read, the latest first, each with the files it is made of
/// and their versions: asked again and again while a query is typed.
#[derive(Default)]
pub(super) struct ProgramCache(Mutex<Vec<(ProgramKey, Arc<ProgramDefinitions>)>>);

type ProgramKey = Vec<(Url, i32)>;

impl ProgramCache {
    /// The files of a program alone, then all those of the workspace, for two
    /// programs.
    const KEPT: usize = 4;

    fn get(&self, key: &ProgramKey) -> Option<Arc<ProgramDefinitions>> {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.iter()
            .find(|(of, _)| of == key)
            .map(|(_, definitions)| Arc::clone(definitions))
    }

    fn keep(&self, key: ProgramKey, definitions: Arc<ProgramDefinitions>) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.insert(0, (key, definitions));
        kept.truncate(Self::KEPT);
    }
}

/// What is around each line of a listing: its modules and its global labels.
struct Surroundings {
    /// The module everything is in, empty for none.
    outer: String,
    /// The global label of before the listing, empty for none.
    global: String,
    /// In the order of the source, so a module comes after those it is in.
    modules: Vec<(String, ops::Range<u32>)>,
    globals: Vec<(String, ops::Range<u32>)>
}

impl Surroundings {
    fn new(listing: &LocatedListing, text: &str, outer: &str, global: String) -> Self {
        let modules = flatten_listing(listing.iter())
            .filter(|token| token.is_module())
            .map(|token| {
                let line = position_of(token).line;
                (
                    token.module_name().to_string(),
                    line + 1..module_body_end_line(text, line)
                )
            })
            .collect();
        Self {
            outer: outer.to_string(),
            global,
            modules,
            globals: global_label_scopes(listing.iter())
        }
    }

    /// The modules `line` is in, from the outermost: `gfx.sprites`.
    fn module_at(&self, line: u32) -> String {
        self.modules
            .iter()
            .filter(|(_, lines)| lines.contains(&line))
            .fold(self.outer.clone(), |path, (name, _)| join(&path, name))
    }

    /// The global label `line` is below, empty if there is none yet.
    fn global_at(&self, line: u32) -> String {
        scope_containing(&self.globals, line).map_or_else(|| self.global.clone(), |(name, _)| name)
    }

    /// The full name of a symbol written `raw` at `line`.
    fn full_name(&self, raw: &str, line: u32) -> Option<String> {
        if let Some(absolute) = raw.strip_prefix("::") {
            return Some(absolute.to_string());
        }
        let module = self.module_at(line);
        if raw.starts_with('.') {
            return Some(join(&module, &format!("{}{raw}", self.global_at(line))));
        }
        Some(join(&module, raw))
    }
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    }
    else {
        format!("{path}.{name}")
    }
}

/// The names `written` can stand for in `module`, the nearest first: basm looks
/// in the module, then in those around it.
fn names_from(module: &str, written: &str) -> Vec<String> {
    if let Some(absolute) = written.strip_prefix("::") {
        return vec![absolute.to_string()];
    }
    let mut names = Vec::new();
    let mut path = module;
    while !path.is_empty() {
        names.push(join(path, written));
        path = path.rsplit_once('.').map_or("", |(around, _)| around);
    }
    names.push(written.to_string());
    names
}

fn position_of(token: &LocatedToken) -> Position {
    let (line, column) = token.span().relative_line_and_column();
    Position {
        line: line.saturating_sub(1) as u32,
        character: column.saturating_sub(1) as u32
    }
}

fn range_at(start: Position, len: usize) -> Range {
    Range {
        start,
        end: Position {
            line: start.line,
            character: start.character + len as u32
        }
    }
}

/// The definitions of `listing`, macros not expanded. Those whose name is only
/// known once assembled (`label_{i}`, `@hidden`, `_`) are left out.
fn definitions_of(listing: &LocatedListing, around: &Surroundings) -> Vec<NamedDefinition> {
    flatten_listing(listing.iter())
        .filter_map(|token| {
            let at = position_of(token);
            let in_module = |raw: &str| around.full_name(raw, at.line);
            let (name, kind, range) = match classify_definition(token)? {
                Definition::Label { name }
                | Definition::Equ { name, .. }
                | Definition::Assign { name, .. }
                    if name.contains('{') || name.starts_with('@') || name == "_" =>
                {
                    return None;
                },
                Definition::Label { name } => {
                    (
                        in_module(name)?,
                        SymbolKind::FUNCTION,
                        range_at(at, name.len())
                    )
                },
                Definition::Equ { name, .. } => {
                    (
                        in_module(name)?,
                        SymbolKind::CONSTANT,
                        range_at(at, name.len())
                    )
                },
                Definition::MacroDefinition { name } => {
                    (
                        in_module(name)?,
                        SymbolKind::FUNCTION,
                        range_at(at, name.len())
                    )
                },
                Definition::Module { name } => {
                    (
                        in_module(name)?,
                        SymbolKind::MODULE,
                        range_at(at, name.len())
                    )
                },
                Definition::Assign { name, .. } => {
                    (
                        if name.starts_with('.') {
                            format!("{}{name}", around.global_at(at.line))
                        }
                        else {
                            name.to_string()
                        },
                        SymbolKind::VARIABLE,
                        range_at(at, name.len())
                    )
                },
                Definition::FunctionDefinition { name } => {
                    (
                        name.to_string(),
                        SymbolKind::FUNCTION,
                        range_at(at, name.len())
                    )
                },
                Definition::Section { name, name_pos, .. } => {
                    let start = Position {
                        line: name_pos.0,
                        character: name_pos.1
                    };
                    let range = range_at(start, name.len());
                    (name, SymbolKind::NAMESPACE, range)
                }
            };
            Some(NamedDefinition { name, kind, range })
        })
        .collect()
}

/// A macro, and where its body is.
struct MacroBody<'a> {
    name: String,
    uri: &'a Url,
    /// Of the first character of the body.
    start: Position,
    value: ValueMacro,
    /// Set once a call has shown that it makes no label, whatever its
    /// arguments: the thousands of other calls have not to be parsed.
    makes_nothing: OnceLock<()>
}

impl<'a> MacroBody<'a> {
    fn new(uri: &'a Url, text: &str, token: &LocatedToken, name: String) -> Option<Self> {
        let code = token.macro_definition_code();
        let line_start: usize = text
            .split_inclusive('\n')
            .take(position_of(token).line as usize)
            .map(str::len)
            .sum();
        let before = &text[..line_start + text[line_start..].find(code)?];
        let arguments = token.macro_definition_arguments();
        let variadic = token.macro_definition_is_variadic();
        Some(Self {
            value: ValueMacro::new(
                name.as_str().into(),
                &arguments,
                code,
                tokenize_macro_body(code, &arguments, variadic),
                None,
                token.macro_flavor(),
                variadic
            ),
            name,
            uri,
            makes_nothing: OnceLock::new(),
            start: Position {
                line: before.matches('\n').count() as u32,
                character: before.rsplit('\n').next().unwrap_or("").chars().count() as u32
            }
        })
    }

    /// Whether an argument can be a whole statement, and so a label or a call.
    fn takes_statements(&self) -> bool {
        self.value
            .code()
            .lines()
            .any(|line| line.trim_start().starts_with('{'))
    }

    /// Where `range` of the expanded text is in the source of the macro: `None`
    /// if the arguments of the call made what is written there.
    fn in_source(&self, expanded: &str, range: Range) -> Option<Location> {
        let line = range.start.line as usize;
        let until = range.end.character as usize;
        let written = self.value.code().lines().nth(line)?;
        let made = expanded.lines().nth(line)?;
        if written.chars().count() < until
            || !written.chars().take(until).eq(made.chars().take(until))
        {
            return None;
        }
        let shift = if line == 0 { self.start.character } else { 0 };
        let moved = |at: Position| {
            Position {
                line: at.line + self.start.line,
                character: at.character + shift
            }
        };
        Some(Location {
            uri: self.uri.clone(),
            range: Range {
                start: moved(range.start),
                end: moved(range.end)
            }
        })
    }
}

/// A file of the program.
struct Source<'a> {
    document: &'a Document,
    text: String,
    listing: Arc<LocatedListing>,
    /// The modules its `INCLUDE`s are in: one empty name if it is in none.
    modules: Vec<String>
}

impl AssemblyAnalyzer {
    /// The names `word`, written at `position`, can stand for, the nearest
    /// first and the word itself last.
    pub(crate) fn names_at(
        &self,
        document: &Document,
        position: Position,
        word: &str
    ) -> Vec<String> {
        let mut names = Vec::new();
        if let Ok(listing) = self.parse_document(document) {
            let around = Surroundings::new(&listing, &document.text(), "", String::new());
            if word.starts_with('.') {
                names.extend(around.full_name(word, position.line));
            }
            else {
                names = names_from(&around.module_at(position.line), word);
            }
        }
        if names.last().is_none_or(|name| name != word) {
            names.push(word.to_string());
        }
        names
    }

    /// The definitions of one file, with the names they have when nothing
    /// includes it from a module.
    pub(super) fn named_definitions(&self, document: &Document) -> Vec<NamedDefinition> {
        let Ok(listing) = self.parse_document(document)
        else {
            return Vec::new();
        };
        let around = Surroundings::new(&listing, &document.text(), "", String::new());
        definitions_of(&listing, &around)
    }

    /// The definitions of all of `documents`, taken as the files of one
    /// program: with the modules their `INCLUDE`s are in, and the labels made by
    /// the macros.
    ///
    /// A label written as it is in the body of a macro is found there, one made
    /// of the arguments is found at the call that gives them.
    pub(crate) fn program_definitions(&self, documents: &[Document]) -> Arc<ProgramDefinitions> {
        let key: ProgramKey = documents
            .iter()
            .map(|document| (document.uri.clone(), document.version))
            .collect();
        if let Some(definitions) = self.program_cache.get(&key) {
            return definitions;
        }
        let definitions = Arc::new(self.read_program(documents));
        self.program_cache.keep(key, Arc::clone(&definitions));
        definitions
    }

    fn read_program(&self, documents: &[Document]) -> ProgramDefinitions {
        let sources = self.sources(documents);
        let macros: Vec<MacroBody<'_>> = sources
            .iter()
            .flat_map(|source| {
                source.around().into_iter().flat_map(move |around| {
                    flatten_listing(source.listing.iter())
                        .filter(|token| token.is_macro_definition())
                        .filter_map(|token| {
                            let line = position_of(token).line;
                            let name = around.full_name(token.macro_definition_name(), line)?;
                            MacroBody::new(&source.document.uri, &source.text, token, name)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        // The first one wins, as for basm which refuses a second.
        let mut by_name: HashMap<&str, &MacroBody<'_>> = HashMap::new();
        for found in &macros {
            by_name.entry(found.name.as_str()).or_insert(found);
        }

        let mut seen = HashSet::new();
        sources
            .par_iter()
            .map(|source| self.definitions_in_program(source, &by_name))
            .collect::<Vec<_>>()
            .into_iter()
            .flatten()
            .filter(|(uri, found)| seen.insert((uri.clone(), found.name.clone())))
            .collect()
    }

    fn definitions_in_program(
        &self,
        source: &Source<'_>,
        macros: &HashMap<&str, &MacroBody<'_>>
    ) -> ProgramDefinitions {
        let uri = &source.document.uri;
        let mut found = Vec::new();
        for around in source.around() {
            found.extend(
                definitions_of(&source.listing, &around)
                    .into_iter()
                    .map(|definition| (uri.clone(), definition))
            );
            if macros.is_empty() {
                continue;
            }
            let calls: Vec<&LocatedToken> = calls_of(&source.listing).collect();
            let made: Vec<ProgramDefinitions> = calls
                .par_iter()
                .map_init(Env::default, |env, call| {
                    let call_site = Location {
                        uri: uri.clone(),
                        range: range_at(position_of(call), call.macro_call_name().len())
                    };
                    let mut made = Vec::new();
                    self.expand_call(call, &around, call_site, macros, env, 0, &mut made);
                    made
                })
                .collect();
            found.extend(made.into_iter().flatten());
        }
        found
    }

    /// Add to `found` the labels made by `call`. `call_site` is where those made
    /// of its arguments are said to be.
    #[allow(clippy::too_many_arguments)]
    fn expand_call(
        &self,
        call: &LocatedToken,
        around: &Surroundings,
        call_site: Location,
        macros: &HashMap<&str, &MacroBody<'_>>,
        env: &mut Env,
        depth: usize,
        found: &mut ProgramDefinitions
    ) {
        let line = position_of(call).line;
        let module = around.module_at(line);
        let Some(called) = names_from(&module, call.macro_call_name())
            .iter()
            .find_map(|name| macros.get(name.as_str()))
        else {
            return;
        };
        if called.makes_nothing.get().is_some() {
            return;
        }
        let Ok(expanded) = MacroWithArgs::build(&called.value, call.macro_call_arguments())
            .and_then(|call| call.expand(env))
        else {
            return;
        };
        let disabled = disabled_parser_warning_categories(&self.config().warnings);
        let Ok(listing) = Self::parse_source(&expanded, None, disabled)
        else {
            return;
        };

        let around = Surroundings::new(&listing, &expanded, &module, around.global_at(line));
        let definitions = definitions_of(&listing, &around);
        if definitions.is_empty()
            && calls_of(&listing).next().is_none()
            && !called.takes_statements()
        {
            let _ = called.makes_nothing.set(());
            return;
        }
        for mut definition in definitions {
            let place = called
                .in_source(&expanded, definition.range)
                .unwrap_or_else(|| call_site.clone());
            definition.range = place.range;
            found.push((place.uri, definition));
        }
        if depth == MAX_MACRO_DEPTH {
            return;
        }
        for nested in calls_of(&listing) {
            let at = position_of(nested);
            let width = expanded
                .lines()
                .nth(at.line as usize)
                .map_or(0, |line| line.chars().count());
            let whole_line = Range {
                start: at,
                end: Position {
                    line: at.line,
                    character: width as u32
                }
            };
            let call_site = called
                .in_source(&expanded, whole_line)
                .unwrap_or_else(|| call_site.clone());
            self.expand_call(nested, &around, call_site, macros, env, depth + 1, found);
        }
    }

    /// `documents` parsed, with the modules each is included from. Those that
    /// do not parse are left out.
    fn sources<'a>(&self, documents: &'a [Document]) -> Vec<Source<'a>> {
        let mut sources: Vec<Source<'a>> = documents
            .par_iter()
            .filter_map(|document| {
                Some(Source {
                    document,
                    text: document.text(),
                    listing: self.parse_document(document).ok()?,
                    modules: Vec::new()
                })
            })
            .collect();

        let canonical = |path: PathBuf| fs_err::canonicalize(&path).unwrap_or(path);
        let places: HashMap<PathBuf, usize> = sources
            .iter()
            .enumerate()
            .filter_map(|(i, source)| {
                Some((canonical(source.document.uri.to_file_path().ok()?), i))
            })
            .collect();
        // For each file, those it includes and the module each is included in.
        let includes: Vec<Vec<(usize, String)>> = sources
            .par_iter()
            .map(|source| {
                let around = Surroundings::new(&source.listing, &source.text, "", String::new());
                flatten_listing(source.listing.iter())
                    .filter(|token| token.is_include())
                    .filter_map(|token| {
                        let LocatedExpr::String(name) = token.include_fname()
                        else {
                            return None;
                        };
                        let path = super::definition::resolve_include_path(
                            name.as_ref(),
                            &source.document.uri
                        )?;
                        let module = around.module_at(position_of(token).line);
                        Some((
                            *places.get(&canonical(path))?,
                            match token.include_namespace() {
                                Some(namespace) => join(&module, namespace),
                                None => module
                            }
                        ))
                    })
                    .collect()
            })
            .collect();

        let included: HashSet<usize> = includes.iter().flatten().map(|(i, _)| *i).collect();
        let mut todo: Vec<(usize, String)> = (0..sources.len())
            .filter(|i| !included.contains(i))
            .map(|i| (i, String::new()))
            .collect();
        let mut seen: HashSet<(usize, String)> = todo.iter().cloned().collect();
        while let Some((i, module)) = todo.pop() {
            for (target, inside) in &includes[i] {
                let inside = if inside.is_empty() {
                    module.clone()
                }
                else {
                    join(&module, inside)
                };
                if inside.matches('.').count() < MAX_INCLUDE_DEPTH
                    && seen.insert((*target, inside.clone()))
                {
                    todo.push((*target, inside));
                }
            }
            sources[i].modules.push(module);
        }
        // Files that only include each other.
        for source in sources
            .iter_mut()
            .filter(|source| source.modules.is_empty())
        {
            source.modules.push(String::new());
        }
        sources
    }
}

impl Source<'_> {
    /// What is around its lines, once for each module it is included from.
    fn around(&self) -> Vec<Surroundings> {
        self.modules
            .iter()
            .map(|module| Surroundings::new(&self.listing, &self.text, module, String::new()))
            .collect()
    }
}

fn calls_of(listing: &LocatedListing) -> impl Iterator<Item = &LocatedToken> {
    flatten_listing(listing.iter()).filter(|token| token.is_call_macro_or_build_struct())
}

/// How well `name` answers `query`, the lower the better; `None` if it does not.
/// As the protocol asks, it is enough that the characters of the query are in
/// the name in their order.
pub(crate) fn match_rank(name: &str, query: &str) -> Option<u8> {
    if name == query {
        return Some(0);
    }
    let (name, query) = (name.to_lowercase(), query.to_lowercase());
    if name == query {
        Some(1)
    }
    else if name.starts_with(&query) {
        Some(2)
    }
    else if name.contains(&query) {
        Some(3)
    }
    else {
        let mut left = name.chars();
        query.chars().all(|c| left.any(|n| n == c)).then_some(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(path: &str, text: &str) -> Document {
        Document::new(crate::test_support::file_uri(path), text.to_string(), 1)
    }

    /// The names and the lines (from 1) of a program of one file.
    fn names(text: &str) -> Vec<(String, u32)> {
        let analyzer = AssemblyAnalyzer::new();
        analyzer
            .program_definitions(&[doc("/main.asm", text)])
            .iter()
            .map(|(_, found)| (found.name.clone(), found.range.start.line + 1))
            .collect()
    }

    fn line_of(text: &str, name: &str) -> Option<u32> {
        names(text)
            .into_iter()
            .find(|(found, _)| found == name)
            .map(|(_, line)| line)
    }

    /// The source and the names are those of a real export by basm.
    #[test]
    fn names_are_those_basm_exports() {
        let text = "\torg 0x4000
before
.a	nop
	module gfx
.early	nop
pen
.wait	nop
width equ 4
tmp = 3
.var = 3
	module deep
bottom	nop
	endmodule
.after	nop
back	nop
	endmodule
.tail	nop
::abs	nop
";
        let expected = [
            ("before", 2),
            ("before.a", 3),
            ("gfx", 4),
            ("gfx.before.early", 5),
            ("gfx.pen", 6),
            ("gfx.pen.wait", 7),
            ("gfx.width", 8),
            ("tmp", 9),
            ("pen.var", 10),
            ("gfx.deep", 11),
            ("gfx.deep.bottom", 12),
            ("gfx.bottom.after", 14),
            ("gfx.back", 15),
            ("back.tail", 17),
            ("abs", 18)
        ]
        .map(|(name, line)| (name.to_string(), line));
        assert_eq!(names(text), expected);
    }

    /// As basm does, odd as these names are.
    #[test]
    fn a_local_before_any_global_keeps_its_dot() {
        assert_eq!(
            names(".x\tnop\n\tmodule gfx\n.y\tnop\n\tendmodule\n"),
            [(".x", 1), ("gfx", 2), ("gfx..y", 3)].map(|(name, line)| (name.to_string(), line))
        );
    }

    #[test]
    fn a_label_of_a_macro_is_at_the_call_when_the_arguments_make_it() {
        let text = "\tmacro mk name
{name}	nop
plain	nop
.in	nop
fixed_{name}	nop
	endm
	module gfx
	mk made
	endmodule
";
        assert_eq!(line_of(text, "gfx.made"), Some(8));
        assert_eq!(line_of(text, "gfx.fixed_made"), Some(8));
        assert_eq!(line_of(text, "gfx.plain"), Some(3));
        assert_eq!(line_of(text, "gfx.plain.in"), Some(4));
    }

    #[test]
    fn macros_that_call_macros_are_followed() {
        let text = "\tmacro inner name
{name}_x	nop
	endm
	macro outer name
	inner {name}
	inner same
	endm
	outer aa
";
        assert_eq!(line_of(text, "aa_x"), Some(8));
        assert_eq!(line_of(text, "same_x"), Some(6));
    }

    #[test]
    fn a_macro_given_statements_is_read_at_each_call() {
        let text = "\tmacro put code\n{code}\n\tendm\n\tput nop\n\tput made\n";
        assert_eq!(line_of(text, "made"), Some(5));
    }

    #[test]
    fn a_program_is_read_again_when_a_file_changes() {
        let analyzer = AssemblyAnalyzer::new();
        let uri = crate::test_support::file_uri("/main.asm");
        let read = |text: &str, version| {
            analyzer.program_definitions(&[Document::new(uri.clone(), text.to_string(), version)])
        };
        let first = read("one\n", 1);
        assert!(Arc::ptr_eq(&first, &read("one\n", 1)));
        assert_eq!(read("two\n", 2)[0].1.name, "two");
    }

    #[test]
    fn a_macro_that_calls_itself_ends() {
        let text = "\tmacro again name\n{name}\tnop\n\tagain {name}\n\tendm\n\tagain aa\n";
        assert_eq!(line_of(text, "aa"), Some(5));
    }

    #[test]
    fn an_included_file_takes_the_modules_of_its_include() {
        let tmp = camino_tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = tmp.path().join(name);
            fs_err::write(&path, text).unwrap();
            Document::new(Url::from_file_path(&path).unwrap(), text.to_string(), 1)
        };
        let documents = [
            file("pen.asm", "pen\tnop\n"),
            file("bar.asm", "bar\tnop\n"),
            file(
                "main.asm",
                "\tmodule gfx\n\tinclude \"pen.asm\"\n\tendmodule\n\tinclude \"bar.asm\" namespace \"foo\"\n"
            )
        ];
        let names: Vec<String> = AssemblyAnalyzer::new()
            .program_definitions(&documents)
            .iter()
            .map(|(_, found)| found.name.clone())
            .collect();
        assert_eq!(names, ["gfx.pen", "foo.bar", "gfx"]);
    }

    #[test]
    fn a_word_is_looked_for_in_its_modules_first() {
        let analyzer = AssemblyAnalyzer::new();
        let text =
            "\tmodule gfx\n\tmodule deep\npen\n.l\tjp .l\n\tendmodule\n\tendmodule\n\tjp pen\n";
        let document = doc("/main.asm", text);
        let at = |line, word| analyzer.names_at(&document, Position { line, character: 0 }, word);
        assert_eq!(at(3, "pen"), ["gfx.deep.pen", "gfx.pen", "pen"]);
        assert_eq!(at(3, ".l"), ["gfx.deep.pen.l", ".l"]);
        assert_eq!(at(6, "pen"), ["pen"]);
    }

    #[test]
    fn the_best_answers_to_a_query_come_first() {
        let rank = |name| match_rank(name, "draw");
        assert_eq!(rank("draw"), Some(0));
        assert_eq!(rank("DRAW"), Some(1));
        assert_eq!(rank("draw.loop"), Some(2));
        assert_eq!(rank("gfx.draw"), Some(3));
        assert_eq!(rank("do_raw"), Some(4));
        assert_eq!(rank("ward"), None);
        assert_eq!(match_rank("any", ""), Some(2));
    }
}

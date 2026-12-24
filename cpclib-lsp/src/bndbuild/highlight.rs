//! What each piece of a build file is: a YAML document (rules, their keys, targets and commands)
//! with Jinja constructs anywhere in it. Read a line at a time, as it is typed, rather than from
//! the parsed file, which would leave a file with an error without colours.

use std::collections::HashSet;
use std::sync::LazyLock;

use super::token::*;

/// The commands bndbuild knows, under all their names.
static COMMANDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    cpclib_bndbuild::lsp::TASK_TYPES
        .iter()
        .flat_map(|task| task.names.iter().copied())
        .collect()
});

const JINJA_KEYWORDS: &[&str] = &[
    "for", "endfor", "in", "if", "elif", "else", "endif", "block", "endblock", "extends",
    "include", "import", "from", "macro", "endmacro", "call", "endcall", "filter", "endfilter",
    "set", "endset", "raw", "endraw", "not", "and", "or", "is", "recursive", "as", "with",
    "endwith", "without", "context", "scoped", "do", "autoescape", "endautoescape", "ignore",
    "missing", "true", "false", "none", "True", "False", "None"
];

const YAML_WORDS: &[&str] = &[
    "true", "false", "yes", "no", "on", "off", "null", "True", "False", "Yes", "No", "On", "Off",
    "Null", "TRUE", "FALSE", "YES", "NO", "ON", "OFF", "NULL", "~"
];

/// A piece of a line, in bytes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Piece {
    pub start: usize,
    pub end: usize,
    pub token_type: u32,
    pub modifiers: u32
}

/// What the value of a key is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Targets,
    Dependencies,
    /// Command lines.
    Tasks,
    Other
}

impl Value {
    fn of(key: &str) -> Self {
        if TGT_KEY_NAMES.contains(&key) {
            Self::Targets
        }
        else if DEP_KEY_NAMES.contains(&key) {
            Self::Dependencies
        }
        else if TASK_KEY_NAMES.contains(&key) {
            Self::Tasks
        }
        else {
            Self::Other
        }
    }
}

/// The key whose value the next lines may go on with.
#[derive(Clone, Copy, Debug)]
struct Key {
    value: Value,
    /// Its column: what is deeper is its value.
    column: usize,
    /// Its value is a block scalar (`|`, `>`): text up to a line that is not deeper.
    block: bool,
    /// A command name is expected next.
    command: bool
}

/// A Jinja construct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Jinja {
    /// `{# #}`
    Comment,
    /// `{% %}`
    Statement,
    /// `{{ }}`
    Expression
}

impl Jinja {
    fn starting(text: &str) -> Option<Self> {
        match text.as_bytes() {
            [b'{', b'#', ..] => Some(Self::Comment),
            [b'{', b'%', ..] => Some(Self::Statement),
            [b'{', b'{', ..] => Some(Self::Expression),
            _ => None
        }
    }

    fn end(self) -> &'static str {
        match self {
            Self::Comment => "#}",
            Self::Statement => "%}",
            Self::Expression => "}}"
        }
    }
}

/// The lines of a build file, given one after the other.
#[derive(Default)]
pub(super) struct Highlighter {
    /// The construct the previous line ended in.
    jinja: Option<Jinja>,
    key: Option<Key>
}

impl Highlighter {
    /// The pieces of the next line (without its end), in order.
    pub(super) fn line(&mut self, text: &str) -> Vec<Piece> {
        let mut line = Line {
            text,
            at: 0,
            pieces: Vec::new(),
            jinja: None
        };
        if let Some(jinja) = self.jinja.take() {
            line.inside(jinja);
            line.value(Value::Other, false);
        }
        else {
            self.yaml(&mut line);
        }
        self.jinja = line.jinja;
        line.pieces
    }

    fn yaml(&mut self, line: &mut Line) {
        line.spaces();
        if line.rest().is_empty() {
            return;
        }
        let column = line.at;
        if let Some(key) = self.key.as_mut().filter(|key| key.block) {
            if column > key.column {
                let command = std::mem::take(&mut key.command);
                line.scalar(key.value, command);
                return;
            }
            self.key = None;
        }
        // a statement alone on its line says nothing of the structure
        if line.rest().starts_with("{%") || line.rest().starts_with("{#") {
            line.value(Value::Other, false);
            return;
        }
        if line.rest().starts_with('#') {
            line.push_to_end(TT_COMMENT);
            return;
        }
        let mut item = false;
        while line.rest() == "-" || line.rest().starts_with("- ") || line.rest().starts_with("-\t")
        {
            item = true;
            line.push(1, TT_OPERATOR, 0);
            line.spaces();
        }
        if let Some(length) = key_length(line.rest()) {
            let name = line.rest()[..length].trim_end();
            let modifiers = if RULE_KEYS.contains(name) {
                MOD_DECLARATION
            }
            else {
                0
            };
            let value = Value::of(name);
            let column = line.at;
            line.push(name.len(), TT_ENUM_MEMBER, modifiers);
            line.spaces();
            line.push(1, TT_OPERATOR, 0);
            line.spaces();
            let block = line.rest().starts_with(['|', '>']);
            let empty = line.rest().is_empty() || line.rest().starts_with('#');
            if block {
                let length = line.rest().find([' ', '\t', '#']);
                line.push(length.unwrap_or(line.rest().len()), TT_OPERATOR, 0);
                line.value(Value::Other, false);
            }
            else {
                line.value(value, true);
            }
            self.key = Some(Key {
                value,
                column,
                block,
                command: block || empty
            });
            return;
        }
        match &mut self.key {
            // the items of a list may be right under its key
            Some(key) if column > key.column || (item && column == key.column) => {
                let command = std::mem::take(&mut key.command) || item;
                let block = item && line.rest().starts_with(['|', '>']);
                if block {
                    line.push_to_end(TT_OPERATOR);
                    self.key = Some(Key {
                        column,
                        block,
                        command: true,
                        ..*key
                    });
                }
                else {
                    let value = key.value;
                    line.value(value, command);
                }
            },
            _ => {
                self.key = None;
                line.value(Value::Other, false);
            }
        }
    }
}

/// The length of the key `text` starts with, up to its colon: a name, `:`, then a space or
/// nothing (`http://`, `C:\` and `a:b` are values).
fn key_length(text: &str) -> Option<usize> {
    let name = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
        .filter(|end| *end > 0)?;
    let after = text[name..].trim_start_matches([' ', '\t']);
    let colon = text.len() - after.len();
    let next = after.strip_prefix(':')?;
    (next.is_empty() || next.starts_with([' ', '\t'])).then_some(colon)
}

struct Line<'a> {
    text: &'a str,
    /// The next byte to read.
    at: usize,
    pieces: Vec<Piece>,
    /// The construct the line ends in.
    jinja: Option<Jinja>
}

impl<'a> Line<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn spaces(&mut self) {
        self.at += self.rest().len() - self.rest().trim_start_matches([' ', '\t']).len();
    }

    /// The next `length` bytes are a `token_type`.
    fn push(&mut self, length: usize, token_type: u32, modifiers: u32) {
        if length > 0 {
            self.pieces.push(Piece {
                start: self.at,
                end: self.at + length,
                token_type,
                modifiers
            });
        }
        self.at += length;
    }

    fn push_to_end(&mut self, token_type: u32) {
        self.push(self.rest().trim_end().len(), token_type, 0);
        self.at = self.text.len();
    }

    /// The rest of the line as a value outside a block scalar: it may end with a comment.
    fn value(&mut self, value: Value, command: bool) {
        let rest = self.rest();
        let word = rest.split(" #").next().unwrap_or(rest).trim();
        if value == Value::Other && command && YAML_WORDS.contains(&word) {
            self.spaces();
            self.push(word.len(), TT_KEYWORD, 0);
        }
        self.words(value, command, true);
    }

    /// The rest of the line as a part of a block scalar: `#` is text.
    fn scalar(&mut self, value: Value, command: bool) {
        self.words(value, command, false);
    }

    fn words(&mut self, value: Value, mut command: bool, comments: bool) {
        // whether a word starts here
        let mut starts = true;
        while let Some(first) = self.rest().chars().next() {
            let rest = self.rest();
            if let Some(jinja) = Jinja::starting(rest) {
                self.construct(jinja);
                // its text is the start of the word that follows
                starts = false;
                command = false;
                continue;
            }
            if matches!(first, ' ' | '\t') {
                self.spaces();
                starts = true;
                continue;
            }
            if comments && first == '#' && starts {
                self.push_to_end(TT_COMMENT);
                return;
            }
            if starts && matches!(first, '"' | '\'') {
                if let Some(end) = closing(rest) {
                    self.quoted(end);
                    starts = false;
                    command = false;
                    continue;
                }
            }
            if value != Value::Tasks && matches!(first, '[' | ']' | ',') {
                self.push(1, TT_OPERATOR, 0);
                starts = true;
                continue;
            }
            match value {
                Value::Targets | Value::Dependencies => {
                    let modifiers = if value == Value::Targets {
                        MOD_DECLARATION
                    }
                    else {
                        0
                    };
                    self.push(word_length(rest, &[',', ']']), TT_LABEL, modifiers);
                    starts = false;
                },
                Value::Tasks if command => {
                    // a command whose errors are ignored
                    if first == '-' {
                        self.push(1, TT_OPERATOR, 0);
                    }
                    let length = word_length(self.rest(), &[]);
                    if COMMANDS.contains(&self.rest()[..length]) {
                        self.push(length, TT_FUNCTION, 0);
                    }
                    else {
                        self.at += length;
                    }
                    command = false;
                    starts = false;
                },
                Value::Tasks if rest.starts_with("$@") || rest.starts_with("$<") => {
                    self.push(2, TT_VARIABLE, 0);
                    starts = false;
                },
                Value::Tasks if starts && is_option(rest) => {
                    self.push(word_length(rest, &['=', '$', '"', '\'']), TT_MACRO, 0);
                    starts = false;
                },
                _ => {
                    self.at += first.len_utf8();
                    // `NAME="..."`
                    starts = first == '=' && value == Value::Tasks;
                }
            }
        }
    }

    /// A string whose closing quote is at `end`, its Jinja constructs apart.
    fn quoted(&mut self, end: usize) {
        let end = self.at + end + 1;
        while self.at < end {
            let length = (self.at..end)
                .find(|at| {
                    self.text.is_char_boundary(*at) && Jinja::starting(&self.text[*at..]).is_some()
                })
                .map_or(end - self.at, |at| at - self.at);
            self.push(length, TT_STRING, 0);
            if self.at < end
                && let Some(jinja) = Jinja::starting(self.rest())
            {
                self.construct(jinja);
            }
        }
    }

    /// A Jinja construct, from its start.
    fn construct(&mut self, jinja: Jinja) {
        if jinja != Jinja::Comment {
            let trimmed = usize::from(self.rest()[2..].starts_with(['-', '+']));
            self.push(2 + trimmed, TT_OPERATOR, 0);
        }
        self.inside(jinja);
    }

    /// The inside of a Jinja construct up to its end, or to the line's.
    fn inside(&mut self, jinja: Jinja) {
        if jinja == Jinja::Comment {
            match self.rest().find(jinja.end()) {
                Some(end) => self.push(end + 2, TT_COMMENT, 0),
                None => {
                    self.push_to_end(TT_COMMENT);
                    self.jinja = Some(jinja);
                }
            }
            return;
        }
        let mut filter = false;
        loop {
            self.spaces();
            let rest = self.rest();
            let Some(first) = rest.chars().next()
            else {
                self.jinja = Some(jinja);
                return;
            };
            let trimmed = rest.strip_prefix(['-', '+']).unwrap_or(rest);
            if trimmed.starts_with(jinja.end()) {
                self.push(rest.len() - trimmed.len() + 2, TT_OPERATOR, 0);
                return;
            }
            if matches!(first, '"' | '\'') {
                let length = closing(rest).map_or(rest.len(), |end| end + 1);
                self.push(length, TT_STRING, 0);
            }
            else if first.is_ascii_digit() {
                let length = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
                    .unwrap_or(rest.len());
                self.push(length, TT_NUMBER, 0);
            }
            else if first.is_alphabetic() || first == '_' {
                let length = rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                let called = rest[length..].trim_start().starts_with('(');
                let token_type = if JINJA_KEYWORDS.contains(&&rest[..length]) {
                    TT_KEYWORD
                }
                else if filter || called {
                    TT_FUNCTION
                }
                else {
                    TT_VARIABLE
                };
                self.push(length, token_type, 0);
            }
            else {
                self.push(first.len_utf8(), TT_OPERATOR, 0);
            }
            filter = first == '|';
        }
    }
}

/// Where the quote `text` starts with is closed, if it is in the line.
fn closing(text: &str) -> Option<usize> {
    let quote = text.chars().next()?;
    let mut escaped = false;
    text.char_indices().skip(1).find_map(|(at, c)| {
        let ends = c == quote && !escaped;
        escaped = c == '\\' && quote == '"' && !escaped;
        ends.then_some(at)
    })
}

/// The length of the word `text` starts with: up to a space, a Jinja construct, or one of
/// `ends` past its first character.
fn word_length(text: &str, ends: &[char]) -> usize {
    text.char_indices()
        .find(|(at, c)| {
            matches!(c, ' ' | '\t')
                || Jinja::starting(&text[*at..]).is_some()
                || (*at > 0 && ends.contains(c))
        })
        .map_or(text.len(), |(at, _)| at)
}

/// `-o`, `--output`; not `-`, `--` nor `-1`.
fn is_option(text: &str) -> bool {
    text.strip_prefix('-')
        .map(|name| name.strip_prefix('-').unwrap_or(name))
        .is_some_and(|name| name.starts_with(|c: char| c.is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text`'s pieces: their line, their text, what they are.
    fn pieces(text: &str) -> Vec<(usize, &str, u32)> {
        let mut highlighter = Highlighter::default();
        text.lines()
            .enumerate()
            .flat_map(|(number, line)| {
                highlighter
                    .line(line)
                    .into_iter()
                    .map(|piece| (number, &line[piece.start..piece.end], piece.token_type))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The same without the operators.
    fn words(text: &str) -> Vec<(&str, u32)> {
        pieces(text)
            .into_iter()
            .filter(|(.., kind)| *kind != TT_OPERATOR)
            .map(|(_, text, kind)| (text, kind))
            .collect()
    }

    #[test]
    fn a_rule_has_its_keys_files_commands_and_options() {
        let text = "- tgt: a.o b.o\n  dep: a.asm\n  phony: true # always\n  help: It's no trap\n  cmd:\n    - basm $< -o $@ -DX=1 --sym=a.sym\n    - -rm a.o\n    - unheardof -v\n";
        assert_eq!(words(text), [
            ("tgt", TT_ENUM_MEMBER),
            ("a.o", TT_LABEL),
            ("b.o", TT_LABEL),
            ("dep", TT_ENUM_MEMBER),
            ("a.asm", TT_LABEL),
            ("phony", TT_ENUM_MEMBER),
            ("true", TT_KEYWORD),
            ("# always", TT_COMMENT),
            ("help", TT_ENUM_MEMBER),
            ("cmd", TT_ENUM_MEMBER),
            ("basm", TT_FUNCTION),
            ("$<", TT_VARIABLE),
            ("-o", TT_MACRO),
            ("$@", TT_VARIABLE),
            ("-DX", TT_MACRO),
            ("--sym", TT_MACRO),
            ("rm", TT_FUNCTION),
            ("-v", TT_MACRO),
        ]);
    }

    #[test]
    fn a_hash_a_colon_and_an_apostrophe_inside_words_are_text() {
        let text =
            "- tgt: a#b\n  cmd: echo http://a.b/#c it's no 12:30 'one two' N=\"x y\" # said\n";
        assert_eq!(words(text), [
            ("tgt", TT_ENUM_MEMBER),
            ("a#b", TT_LABEL),
            ("cmd", TT_ENUM_MEMBER),
            ("echo", TT_FUNCTION),
            ("'one two'", TT_STRING),
            ("\"x y\"", TT_STRING),
            ("# said", TT_COMMENT),
        ]);
    }

    #[test]
    fn a_block_scalar_is_one_command_and_has_no_comment() {
        let text = "- tgt: a\n  cmd: |\n    basm a.asm\n      # -o a\n    echo b\n  help: x\n";
        assert_eq!(words(text), [
            ("tgt", TT_ENUM_MEMBER),
            ("a", TT_LABEL),
            ("cmd", TT_ENUM_MEMBER),
            ("basm", TT_FUNCTION),
            ("-o", TT_MACRO),
            ("help", TT_ENUM_MEMBER),
        ]);
    }

    #[test]
    fn lists_are_of_their_key() {
        let text = "- dep:\n  - a.asm\n  - \"b c.asm\"\n  tgt: [x.o, y.o]\n- cmd:\n  - echo a\n";
        assert_eq!(words(text), [
            ("dep", TT_ENUM_MEMBER),
            ("a.asm", TT_LABEL),
            ("\"b c.asm\"", TT_STRING),
            ("tgt", TT_ENUM_MEMBER),
            ("x.o", TT_LABEL),
            ("y.o", TT_LABEL),
            ("cmd", TT_ENUM_MEMBER),
            ("echo", TT_FUNCTION),
        ]);
    }

    #[test]
    fn jinja_is_read_over_several_lines_and_inside_strings() {
        let text = "{# a: 'comment\n  - tgt: no #}\n{%- set names = [\n  \"a\", 12] -%}\n{% for n in names | sort %}\n- tgt: {{ n }}.o\n  dep: \"{{ path(n) }}/x\"\n{% endfor %}\n";
        assert_eq!(words(text), [
            ("{# a: 'comment", TT_COMMENT),
            ("  - tgt: no #}", TT_COMMENT),
            ("set", TT_KEYWORD),
            ("names", TT_VARIABLE),
            ("\"a\"", TT_STRING),
            ("12", TT_NUMBER),
            ("for", TT_KEYWORD),
            ("n", TT_VARIABLE),
            ("in", TT_KEYWORD),
            ("names", TT_VARIABLE),
            ("sort", TT_FUNCTION),
            ("tgt", TT_ENUM_MEMBER),
            ("n", TT_VARIABLE),
            (".o", TT_LABEL),
            ("dep", TT_ENUM_MEMBER),
            ("\"", TT_STRING),
            ("path", TT_FUNCTION),
            ("n", TT_VARIABLE),
            ("/x\"", TT_STRING),
            ("endfor", TT_KEYWORD),
        ]);
    }

    /// The pieces of any text are in order, apart, and on its characters: what the protocol asks.
    #[test]
    fn pieces_never_overlap() {
        let bits = [
            "- ", "tgt:", " ", "é", "\"", "'", "{{", "}}", "{%", "%}", "{#", "#}", "#", "\n",
            "cmd: |", "-o", "$@", "[", ",", "basm", "\\", "  ", "a", "|", "-", "𝄞"
        ];
        let mut random = 7u32;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..12 {
                random = random.wrapping_mul(1_103_515_245).wrapping_add(12345);
                text.push_str(bits[(random >> 16) as usize % bits.len()]);
            }
            let mut highlighter = Highlighter::default();
            for line in text.lines() {
                let mut last = 0;
                for piece in highlighter.line(line) {
                    assert!(piece.start >= last && piece.end > piece.start, "{text:?}");
                    assert!(line.get(piece.start..piece.end).is_some(), "{text:?}");
                    last = piece.end;
                }
            }
        }
    }
}

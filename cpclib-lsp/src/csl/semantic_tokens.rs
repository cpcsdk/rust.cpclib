//! Semantic tokens (syntax highlighting) for CSL files.
//!
//! Read line by line, not from the parse: a script being typed keeps its
//! colours, although the parser stops at its first error.

use cpclib_csl::lsp::INSTRUCTION_SPECS;
use tower_lsp::lsp_types::*;

use super::CslAnalyzer;
use super::token::*;
use crate::common::document::{Document, byte_offset_to_utf16_col};

/// A piece of a line, in bytes of it, and its type.
type Piece = (usize, usize, u32);

impl CslAnalyzer {
    pub fn semantic_tokens(&self, document: &Document) -> Vec<SemanticToken> {
        let mut result = Vec::new();
        let mut last = (0u32, 0u32);
        for (number, line) in document.text().lines().enumerate() {
            let number = number as u32;
            for (start, end, token_type) in pieces(line) {
                let from = byte_offset_to_utf16_col(line, start) as u32;
                let to = byte_offset_to_utf16_col(line, end) as u32;
                let delta_line = number - last.0;
                result.push(SemanticToken {
                    delta_line,
                    delta_start: if delta_line == 0 { from - last.1 } else { from },
                    length: to - from,
                    token_type,
                    token_modifiers_bitset: 0
                });
                last = (number, from);
            }
        }
        result
    }
}

/// The instruction, its arguments, the comment. A first word that is no
/// instruction has no colour.
fn pieces(line: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut first = true;
    for (start, end) in split(line) {
        let text = &line[start..end];
        if text.starts_with(';') {
            pieces.push((start, end, TT_COMMENT));
        }
        else if text.starts_with('\'') {
            string(line, start, end, &mut pieces);
        }
        else if first {
            if is_instruction(text) {
                pieces.push((start, end, TT_KEYWORD));
            }
        }
        else if text.starts_with(|c: char| c.is_ascii_digit()) {
            pieces.push((start, end, TT_NUMBER));
        }
        else {
            pieces.push((start, end, TT_ENUM_MEMBER));
        }
        first = false;
    }
    pieces
}

/// `cls_load` is the misspelling the parser takes for `csl_load`.
fn is_instruction(word: &str) -> bool {
    word.eq_ignore_ascii_case("cls_load")
        || INSTRUCTION_SPECS
            .iter()
            .any(|spec| spec.name.eq_ignore_ascii_case(word))
}

/// A quoted string, its `\(KEY)` escapes apart.
fn string(line: &str, start: usize, end: usize, pieces: &mut Vec<Piece>) {
    let mut from = start;
    let mut at = start;
    while at < end {
        match escape(&line[at..end]) {
            Some(length) => {
                if from < at {
                    pieces.push((from, at, TT_STRING));
                }
                pieces.push((at, at + length, TT_ENUM_MEMBER));
                at += length;
                from = at;
            },
            None => at += line[at..].chars().next().map_or(1, char::len_utf8)
        }
    }
    if from < end {
        pieces.push((from, end, TT_STRING));
    }
}

/// The length of the `\(KEY)` escape `text` starts with.
fn escape(text: &str) -> Option<usize> {
    SPECIAL_KEYS
        .iter()
        .map(|key| key.escape_sequence())
        .find(|escape| text.starts_with(escape))
        .map(str::len)
}

/// The words of `line`, in bytes: a `'...'` string is one, whatever it
/// has, and a comment goes to the end of the line.
fn split(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let blank = |byte: u8| matches!(byte, b' ' | b'\t' | b',' | b'\r');
    let mut words = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if blank(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        match bytes[at] {
            b';' => at = line.trim_end().len(),
            b'\'' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'\'' {
                    // `\(')` does not close the string
                    at += escape(line.get(at..).unwrap_or_default()).unwrap_or(1);
                }
                at = (at + 1).min(bytes.len());
            },
            _ => {
                while at < bytes.len() && !blank(bytes[at]) && !matches!(bytes[at], b';' | b'\'') {
                    at += 1;
                }
            },
        }
        words.push((start, at));
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &str) -> Vec<(&str, u32)> {
        pieces(line)
            .into_iter()
            .map(|(start, end, kind)| (&line[start..end], kind))
            .collect()
    }

    #[test]
    fn a_line_has_its_instruction_arguments_and_comment() {
        assert_eq!(
            read("disk_insert A 'my disc.dsk' ; it's the disc"),
            [
                ("disk_insert", TT_KEYWORD),
                ("A", TT_ENUM_MEMBER),
                ("'my disc.dsk'", TT_STRING),
                ("; it's the disc", TT_COMMENT)
            ]
        );
        assert_eq!(
            read("joystick 0,right,up"),
            [
                ("joystick", TT_KEYWORD),
                ("0", TT_NUMBER),
                ("right", TT_ENUM_MEMBER),
                ("up", TT_ENUM_MEMBER)
            ]
        );
        assert_eq!(
            read("wait 100;x"),
            [("wait", TT_KEYWORD), ("100", TT_NUMBER), (";x", TT_COMMENT)]
        );
    }

    #[test]
    fn the_keys_of_a_text_are_apart() {
        assert_eq!(
            read(r"key_output 'RUN\(RET)it\(')s'"),
            [
                ("key_output", TT_KEYWORD),
                ("'RUN", TT_STRING),
                (r"\(RET)", TT_ENUM_MEMBER),
                ("it", TT_STRING),
                (r"\(')", TT_ENUM_MEMBER),
                ("s'", TT_STRING)
            ]
        );
    }

    #[test]
    fn a_line_being_typed_is_read() {
        assert_eq!(read("disk_ins"), []);
        assert_eq!(
            read("disk_insert 'é"),
            [("disk_insert", TT_KEYWORD), ("'é", TT_STRING)]
        );
        assert_eq!(
            read(r"key_output 'a\("),
            [("key_output", TT_KEYWORD), (r"'a\(", TT_STRING)]
        );
        assert_eq!(read("  "), []);
    }

    #[test]
    fn places_are_relative_and_in_utf16_units() {
        let document = Document::new_with_language(
            Url::parse("file:///t.csl").unwrap(),
            "reset ; \u{1F600}\n\nkey_output '\u{1F600}\\(RET)'\n".to_string(),
            1,
            Some("csl")
        );
        let tokens: Vec<_> = CslAnalyzer::new()
            .semantic_tokens(&document)
            .into_iter()
            .map(|t| (t.delta_line, t.delta_start, t.length))
            .collect();
        assert_eq!(
            tokens,
            [
                (0, 0, 5),
                (0, 6, 4),
                (2, 0, 10),
                (0, 11, 3),
                (0, 3, 6),
                (0, 6, 1)
            ]
        );
    }
}

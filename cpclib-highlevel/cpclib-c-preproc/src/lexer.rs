use std::rc::Rc;

use crate::{Diagnostic, Kind, Loc, Token};

/// Longest first
const PUNCTUATORS: &[&str] = &[
    "...", "<<=", ">>=", "->", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "*=",
    "/=", "%=", "+=", "-=", "&=", "^=", "|=", "##", "[", "]", "(", ")", "{", "}", ".", "&", "*",
    "+", "-", "~", "!", "/", "%", "<", ">", "^", "|", "?", ":", ";", "=", ",", "#"
];

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The text without its line continuations, each byte with its real position
struct Chars {
    bytes: Vec<u8>,
    positions: Vec<u32>
}

impl Chars {
    fn new(text: &str) -> Self {
        let text = text.as_bytes();
        let mut bytes = Vec::with_capacity(text.len());
        let mut positions = Vec::with_capacity(text.len() + 1);
        let mut i = 0;
        while i < text.len() {
            if text[i] == b'\\' {
                if text.get(i + 1) == Some(&b'\n') {
                    i += 2;
                    continue;
                }
                if text[i + 1..].starts_with(b"\r\n") {
                    i += 3;
                    continue;
                }
            }
            bytes.push(text[i]);
            positions.push(i as u32);
            i += 1;
        }
        positions.push(text.len() as u32);
        Self { bytes, positions }
    }

    fn text(&self, start: usize, end: usize) -> Rc<str> {
        String::from_utf8_lossy(&self.bytes[start..end]).into()
    }
}

pub(crate) fn lex(text: &str, file: u32) -> Vec<Token> {
    let chars = Chars::new(text);
    let src = &chars.bytes;
    let no_hide: Rc<[Rc<str>]> = Rc::new([]);
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    let mut bol = true;
    let mut space = false;

    while i < src.len() {
        let c = src[i];
        if c == b'\n' {
            bol = true;
            space = false;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            space = true;
            i += 1;
            continue;
        }
        if src[i..].starts_with(b"//") {
            while i < src.len() && src[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        let start = i;
        let mut value = None;
        let kind = if src[i..].starts_with(b"/*") {
            match src[i + 2..].windows(2).position(|w| w == b"*/") {
                Some(len) => {
                    i += len + 4;
                    space = true;
                    continue;
                },
                None => {
                    i = src.len();
                    Kind::Bad("this comment is never closed")
                }
            }
        }
        else if c == b'"' || c == b'\'' {
            i += 1;
            while i < src.len() && src[i] != c && src[i] != b'\n' {
                i += if src[i] == b'\\' { 2 } else { 1 };
            }
            i = i.min(src.len());
            if i < src.len() && src[i] == c {
                i += 1;
                if c == b'"' { Kind::Str } else { Kind::Char }
            }
            else {
                Kind::Bad("this literal is never closed")
            }
        }
        else if c.is_ascii_digit()
            || (c == b'.' && src.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            while i < src.len() && (is_ident(src[i]) || src[i] == b'.') {
                i += 1;
            }
            Kind::Number
        }
        else if is_ident(c) {
            while i < src.len() && is_ident(src[i]) {
                i += 1;
            }
            if &src[start..i] == b"__asm" {
                const END: &[u8] = b"__endasm";
                match src[i..].windows(END.len()).position(|w| w == END) {
                    Some(len) => {
                        value = Some(chars.text(i, i + len));
                        i += len + END.len();
                        Kind::Asm
                    },
                    None => {
                        i = src.len();
                        Kind::Bad("this `__asm` has no `__endasm`")
                    }
                }
            }
            else {
                Kind::Ident
            }
        }
        else if let Some(p) = PUNCTUATORS
            .iter()
            .find(|p| src[i..].starts_with(p.as_bytes()))
        {
            i += p.len();
            Kind::Punct
        }
        else {
            i += 1;
            while i < src.len() && src[i] & 0xC0 == 0x80 {
                i += 1;
            }
            Kind::Bad("this character has no meaning in C")
        };

        out.push(Token {
            kind,
            text: value.unwrap_or_else(|| chars.text(start, i)),
            loc: Loc {
                file,
                start: chars.positions[start],
                end: chars.positions[i - 1] + 1
            },
            bol,
            space,
            hide: no_hide.clone()
        });
        bol = false;
        space = false;
    }
    out
}

fn unescape(token: &Token) -> Result<Vec<u8>, Diagnostic> {
    let error = |message: &str| Diagnostic::new(token.loc, message);
    let text = token.text.as_bytes();
    let mut chars = text[1..text.len() - 1].iter().copied().peekable();
    let mut out = Vec::new();
    while let Some(c) = chars.next() {
        if !c.is_ascii() {
            return Err(error(
                "only ASCII characters can be written in a literal; use \\x.. for the others"
            ));
        }
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let c = chars.next().ok_or_else(|| error("incomplete escape"))?;
        out.push(match c {
            b'n' => 10,
            b'r' => 13,
            b't' => 9,
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'v' => 11,
            b'\\' | b'\'' | b'"' | b'?' => c,
            b'x' => {
                let mut value = 0u32;
                let mut digits = 0;
                while let Some(d) = chars.peek().and_then(|c| (*c as char).to_digit(16)) {
                    value = value.saturating_mul(16) + d;
                    digits += 1;
                    chars.next();
                }
                if digits == 0 || value > 255 {
                    return Err(error("\\x needs a value between 0 and FF"));
                }
                value as u8
            },
            b'0'..=b'7' => {
                let mut value = (c - b'0') as u32;
                for _ in 0..2 {
                    if let Some(d) = chars.peek().and_then(|c| (*c as char).to_digit(8)) {
                        value = value * 8 + d;
                        chars.next();
                    }
                }
                u8::try_from(value).map_err(|_| error("this octal escape is above 255"))?
            },
            _ => return Err(error("unknown escape"))
        });
    }
    Ok(out)
}

/// The bytes of a [`Kind::Str`] token, without its final 0
pub fn decode_string(token: &Token) -> Result<Vec<u8>, Diagnostic> {
    unescape(token)
}

/// The value of a [`Kind::Char`] token
pub fn decode_char(token: &Token) -> Result<u8, Diagnostic> {
    match unescape(token)?.as_slice() {
        [c] => Ok(*c),
        _ => Err(Diagnostic::new(token.loc, "one character is expected"))
    }
}

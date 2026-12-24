use cpclib_common::itertools::Itertools;
use cpclib_common::winnow::ascii::{Caseless, line_ending};
use cpclib_common::winnow::combinator::{
    alt, cut_err, eof, opt, peek, preceded, repeat, terminated
};
use cpclib_common::winnow::error::{ContextError, ErrMode, StrContext};
use cpclib_common::winnow::stream::{AsChar, Stream};
use cpclib_common::winnow::token::{any, one_of, take_while};
/// ! Locomotive basic parser routines.
use cpclib_common::winnow::{ModalParser, *};
use paste::paste;

use crate::tokens::*;
use crate::{BasicError, BasicLine, BasicProgram};

type BasicSeveralTokensResult<'src> = ModalResult<Vec<BasicToken>, ContextError<StrContext>>;
type BasicOneTokenResult<'src> = ModalResult<BasicToken, ContextError<StrContext>>;
type BasicLineResult<'src> = ModalResult<BasicLine, ContextError<StrContext>>;
type BasicNameResult<'src> = ModalResult<String, ContextError<StrContext>>;

/// A `,` plus the tokens for the value/parameter right after it - one entry
/// of a comma-separated continuation list (DATA values, DEF FN parameters).
type CommaSeparatedItem = (Vec<BasicToken>, Vec<BasicToken>);
/// An optional comma-separated list: the first item's tokens, plus zero or
/// more [`CommaSeparatedItem`] continuations. `None` when the list itself is
/// absent (e.g. an empty DEF FN parameter list).
type OptCommaSeparatedList = Option<(Vec<BasicToken>, Vec<CommaSeparatedItem>)>;
/// `('(', space, opt(parameter list), space, ')')` as parsed for a `DEF FN`
/// parameter list.
type OptParenthesizedParams = Option<(
    char,
    Vec<BasicToken>,
    OptCommaSeparatedList,
    Vec<BasicToken>,
    char
)>;

/// Builds the single token a variable reference actually is on the wire -
/// never the character-by-character `SimpleToken`s a plain identifier would
/// otherwise fall through to. See `BasicToken::Variable`'s doc comment for
/// the wire format and `BasicTokenNoPrefix::for_variable_sigil` for how
/// `sigil` picks the token byte.
fn variable_token(name: String, sigil: Option<char>) -> BasicToken {
    BasicToken::Variable(
        BasicTokenNoPrefix::for_variable_sigil(sigil),
        name,
        BasicValue::new_integer_by_bytes(0, 0)
    )
}

/// Macro to generate simple keyword parser functions.
/// These functions parse a case-insensitive keyword and return a single token.
macro_rules! simple_keyword_parser {
    ($fn_name:ident, $keyword:expr, $token:ident) => {
        #[doc = concat!("Parse ", $keyword, " keyword")]
        pub fn $fn_name<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
            // A short keyword (DI, ON, TO, ...) is also a valid prefix of
            // countless identifiers (dir, once, total, ...) - with no
            // boundary check this greedily matched the keyword and left
            // the rest of the identifier as unparseable garbage. Confirmed
            // against real programs: "DI" alone swallowed the start of a
            // bare `dir = 0`/`dimx = 90` reference and broke the rest of
            // the line.
            (
                Caseless($keyword),
                peek(alt((
                    ' '.void(),
                    '\t'.void(),
                    ':'.void(),
                    '\n'.void(),
                    '\r'.void(),
                    eof.void()
                )))
            )
                .map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::$token)])
                .parse_next(input)
        }
    };
}

/// Helper function to conditionally append an optional token vector.
#[inline]
fn append_optional(res: &mut Vec<BasicToken>, opt: Option<Vec<BasicToken>>) {
    if let Some(mut tokens) = opt {
        res.append(&mut tokens);
    }
}

// Phase 3 helpers: Common parsing patterns

/// Helper function for the common peek pattern checking for space/tab/colon/newline/eof
#[inline]
fn peek_keyword_end(input: &mut &str) -> ModalResult<(), ContextError<StrContext>> {
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)
}

/// Phase 4: Trait for appending tokens to a list
/// Handles regular Vec<BasicToken>, Option<Vec<BasicToken>>, and Option<(Vec<BasicToken>, Vec<BasicToken>)>
trait AppendToTokenList {
    fn append_to(self, res: &mut Vec<BasicToken>);
    fn size_hint(&self) -> usize;
}

impl AppendToTokenList for Vec<BasicToken> {
    fn append_to(mut self, res: &mut Vec<BasicToken>) {
        res.append(&mut self);
    }

    fn size_hint(&self) -> usize {
        self.len()
    }
}

impl AppendToTokenList for Option<Vec<BasicToken>> {
    fn append_to(self, res: &mut Vec<BasicToken>) {
        if let Some(mut tokens) = self {
            res.append(&mut tokens);
        }
    }

    fn size_hint(&self) -> usize {
        self.as_ref().map_or(0, |v| v.len())
    }
}

impl AppendToTokenList for Option<(Vec<BasicToken>, Vec<BasicToken>)> {
    fn append_to(self, res: &mut Vec<BasicToken>) {
        if let Some((mut first, mut second)) = self {
            res.append(&mut first);
            res.append(&mut second);
        }
    }

    fn size_hint(&self) -> usize {
        self.as_ref().map_or(0, |(a, b)| a.len() + b.len())
    }
}

/// Phase 4: Token list construction macro
/// Eliminates repetitive build_tokens_with_base, append_optional, append_optional_pair patterns
/// Usage: construct_token_list!(base_token, part1, part2, opt_part, opt_pair)
/// Now with pre-allocation to avoid Vec reallocation!
macro_rules! construct_token_list {
    ($base:expr $(, $part:expr)*) => {{
        // Calculate total capacity needed
        let capacity = 1 $(+ AppendToTokenList::size_hint(&$part))*;
        let mut res = Vec::with_capacity(capacity);
        res.push($base);
        $(
            AppendToTokenList::append_to($part, &mut res);
        )*
        res
    }};
}

/// Macro for simple keyword + expression pattern (keyword SPACE expression)
/// Example: RANDOMIZE expr, CLEAR expr, WIDTH expr, etc.
macro_rules! keyword_expr_parser {
    ($fn_name:ident, $keyword:expr, $token:ident, $constraint:expr, $error_msg:expr) => {
        #[doc = concat!("Parse ", $keyword, " keyword followed by expression")]
        pub fn $fn_name<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
            let (_, space, expr) = (
                Caseless($keyword),
                parse_basic_space1,
                cut_err(
                    parse_numeric_expression($constraint).context(StrContext::Label($error_msg))
                )
            )
                .parse_next(input)?;

            Ok(construct_token_list!(
                BasicToken::SimpleToken(BasicTokenNoPrefix::$token),
                space,
                expr
            ))
        }
    };
}

/// Parse complete basic program"],
pub fn parse_basic_program(
    input: &mut &str
) -> ModalResult<BasicProgram, ContextError<StrContext>> {
    repeat(0.., parse_basic_line)
        .map(BasicProgram::new)
        .parse_next(input)
}

/// Parse a line
pub fn parse_basic_line<'src>(input: &mut &'src str) -> BasicLineResult<'src> {
    // tolerate indentation before the line number (e.g. embedded in assembly source)
    let _ = take_while(0.., |c| c == ' ' || c == '\t').parse_next(input)?;

    // get the number
    let line_number = dec_u16_inner
        .context(StrContext::Label("Wrong line number"))
        .parse_next(input)?;

    // forget the first space
    ' '.context(StrContext::Label("Missing space"))
        .parse_next(input)?;

    // get the tokens
    let mut tokens = Vec::new();

    // potential starting spaces before the first instruction or comment
    let mut spaces = parse_basic_space0(input)?;
    tokens.append(&mut spaces);

    // I have seen code starting by ":"
    if opt(':').parse_next(input)?.is_some() {
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::StatementSeparator
        ));
    }

    loop {
        let mut spaces = parse_basic_space0(input)?;
        tokens.append(&mut spaces);

        // Parse an instruction
        match parse_instruction(input) {
            Ok(mut instr) => {
                tokens.append(&mut instr);

                let mut spaces = parse_basic_space0(input)?;
                tokens.append(&mut spaces);

                if input.is_empty() || peek(opt(line_ending)).parse_next(input)?.is_some() {
                    break;
                }

                if opt(':').parse_next(input)?.is_some() {
                    tokens.push(BasicToken::SimpleToken(
                        BasicTokenNoPrefix::StatementSeparator
                    ));
                    continue;
                }

                // Try to parse as REM/comment
                if let Some(comment) = opt(parse_rem).parse_next(input)? {
                    tokens.push(comment);
                    break;
                }

                break;
            },
            Err(e @ ErrMode::Cut(_)) => {
                // `parse_instruction` recognized a specific instruction
                // keyword (one of its `alt` branches committed via
                // `cut_err`, e.g. `parse_symbol`'s fixed 8-row-argument
                // check) and then failed to parse its arguments - a real
                // syntax error, not "no instruction here, try something
                // else". Propagate it rather than silently discarding the
                // malformed statement and whatever input it partially
                // consumed, which previously left the line looking like an
                // empty/valid no-op with no diagnostic at all (found via a
                // `SYMBOL` statement missing one of its 9 required
                // arguments).
                return Err(e);
            },
            Err(_) => {
                // Even if instruction parsing failed, check for inline comment
                if opt::<_, _, ContextError, _>('\'')
                    .parse_next(input)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    let comment_text = take_while(0.., |ch| ch != '\n').parse_next(input)?;
                    // REM comments are unclosed (run to end of line)
                    tokens.push(BasicToken::CommentOrString(
                        BasicTokenNoPrefix::SymbolQuote,
                        comment_text.as_bytes().to_vec(),
                        false
                    ));
                }
                break;
            }
        }
    }

    // Consume trailing newline if present
    let _ = opt::<_, _, ContextError, _>(line_ending).parse_next(input);

    Ok(BasicLine::new(line_number, &tokens))
}

/// Parse any instruction.
/// In opposite to BASIC editor, parameters are verified (i.e. generated BASIC is valid)
pub fn parse_instruction<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let mut res = parse_basic_space0(input)?;

    let mut instruction = alt((
        alt((parse_rem,)).map(|i| vec![i]),
        // Control flow (split for winnow v1)
        alt((
            alt((
                parse_if,
                parse_for,
                parse_next,
                parse_else,
                parse_while,
                parse_wend,
                parse_goto,
                parse_gosub,
                parse_return
            )),
            alt((
                // Before ON expr GOTO, which would take ERROR or BREAK for
                // a variable.
                parse_on_error_goto,
                parse_on_break,
                parse_on_goto_gosub,
                parse_resume,
                parse_error,
                parse_cont,
                parse_every,
                parse_after
            ))
        )),
        // Graphics
        alt((
            alt((
                parse_draw,
                parse_drawr,
                parse_move,
                parse_mover,
                parse_plot,
                parse_plotr,
                parse_origin,
                parse_clg,
                parse_mask
            )),
            alt((
                parse_frame,
                parse_graphics_pen,
                parse_graphics_paper,
                parse_fill
            ))
        )),
        // Screen/Display
        alt((
            alt((
                parse_mode,
                parse_cls,
                parse_locate,
                parse_ink,
                parse_border,
                parse_pen,
                parse_paper,
                // (before WINDOW, which takes SWAP for its first argument)
                parse_window_swap,
                parse_window
            )),
            alt((parse_cursor, parse_tagoff, parse_tag))
        )),
        // Data/Memory
        alt((
            alt((
                parse_def_fn,
                parse_data,
                parse_read,
                parse_restore,
                parse_dim,
                parse_poke,
                parse_out,
                parse_erase,
                parse_swap
            )),
            alt((parse_memory, parse_wait))
        )),
        // File operations & Program control
        alt((
            alt((
                parse_chain,
                parse_merge,
                parse_openin,
                parse_openout,
                parse_closein,
                parse_closeout,
                parse_load,
                parse_save,
                parse_cat
            )),
            alt((parse_new, parse_clear, parse_end, parse_stop))
        )),
        // Math/Misc & I/O
        alt((
            alt((
                parse_deg,
                parse_rad,
                parse_randomize,
                parse_sound,
                parse_ent,
                parse_env,
                parse_release,
                parse_line_input,
                parse_key_def
            )),
            alt((
                parse_key,
                parse_zone,
                parse_width,
                parse_write,
                parse_mid_assign,
                parse_ei,
                parse_di,
                parse_call,
                parse_run
            )),
            alt((parse_input, parse_print))
        )),
        // Utilities & Debug
        alt((
            alt((
                parse_list,
                parse_delete,
                parse_renum,
                parse_auto,
                parse_edit,
                parse_defint,
                parse_defreal,
                parse_defstr,
                parse_tron
            )),
            alt((
                parse_troff,
                // (before SYMBOL, which takes AFTER for its first argument)
                parse_symbol_after,
                parse_symbol,
                parse_speed_ink,
                parse_speed_write,
                parse_speed_key
            ))
        )),
        // Assignment (LET is optional, but checked first since it's a keyword)
        // MID$ assignment is also checked before regular assignment as it's a special form
        alt((parse_rsx, parse_let, parse_mid_assign, parse_assign))
    ))
    .context(StrContext::Label("Unable to parse an instruction"))
    .parse_next(input)?;

    res.append(&mut instruction);

    let mut extra_space = parse_basic_space0.parse_next(input)?;
    res.append(&mut extra_space);

    Ok(res)
}

pub fn parse_assign<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    enum Kind {
        Float,
        Int,
        String
    }
    let var = alt((
        parse_string_variable.map(|v| (Kind::String, v)),
        parse_integer_variable.map(|v| (Kind::Int, v)),
        parse_float_variable.map(|v| (Kind::Float, v))
    ))
    .parse_next(input)?;

    let mut space = (parse_basic_space0, '=', parse_basic_space0).parse_next(input)?;

    let mut val = match var.0 {
        Kind::Float | Kind::Int => {
            cut_err(
                parse_numeric_expression(NumericExpressionConstraint::AssignmentValue)
                    .context(StrContext::Label("Numeric expression expected"))
            )
            .parse_next(input)?
        },
        Kind::String => {
            cut_err(
                parse_string_expression.context(StrContext::Label("String expression expected"))
            )
            .parse_next(input)?
        },
    };

    let mut res = var.1;
    res.append(&mut space.0);
    // `'='.into()` would give `CharEquals` (&3d, raw ASCII) - a real CPC
    // tokenises assignment `=` the same way as comparison `=`, with the
    // dedicated `Equal` token (&ef). Confirmed against a real emulator's
    // own save of `theta=PI/2`.
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Equal));
    res.append(&mut space.2);
    res.append(&mut val);
    Ok(res)
}

pub fn parse_let<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    // LET keyword is optional in Locomotive BASIC, but if present we parse it
    let _ = Caseless("LET").parse_next(input)?;
    let mut space = parse_basic_space1.parse_next(input)?;
    let mut assign = parse_assign(input)?;

    // the ROM keeps the keyword (`LET a%=1` is `A5 20 02 ..`, typed on a 6128)
    let mut res = vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Let)];
    res.append(&mut space);
    res.append(&mut assign);
    Ok(res)
}

/// Parse a comment"],
pub fn parse_rem<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    let sym = alt((
        Caseless("REM").value(BasicTokenNoPrefix::Rem),
        '\''.value(BasicTokenNoPrefix::SymbolQuote)
    ))
    .parse_next(input)?;

    let list = take_while(0.., |ch| ch != '\n').parse_next(input)?;

    // REM comments are unclosed (run to end of line)
    Ok(BasicToken::CommentOrString(
        sym,
        list.as_bytes().to_vec(),
        false
    ))
}

/// `|NAME [, argument]*`: a call to a RSX (a ROM command). An argument is the address of a variable
/// (`@var%`, the way a RSX gives a value back), a string or a numeric expression.
pub fn parse_rsx<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    '|'.parse_next(input)?;
    let name: &str = cut_err(
        take_while(1.., |c: char| {
            c.is_ascii_alphanumeric() || c == '_' || c == '.'
        })
        .context(StrContext::Label("RSX name expected"))
    )
    .parse_next(input)?;

    let mut res = vec![BasicToken::Rsx(name.to_ascii_uppercase())];
    while let Some(mut comma) = opt(parse_comma).parse_next(input)? {
        res.append(&mut comma);
        let mut argument = cut_err(
            alt((
                (
                    '@'.map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::CharAt)),
                    parse_variable
                )
                    .map(|(at, mut variable)| {
                        variable.insert(0, at);
                        variable
                    }),
                parse_string_expression,
                parse_numeric_expression(NumericExpressionConstraint::None)
            ))
            .context(StrContext::Label("RSX argument expected"))
        )
        .parse_next(input)?;
        res.append(&mut argument);
    }
    Ok(res)
}

pub fn parse_basic_space<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    one_of([' ', '\t'])
        .map(|c: char| BasicToken::SimpleToken(c.into()))
        .parse_next(input)
}

pub fn parse_basic_space0<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    repeat(0.., parse_basic_space).parse_next(input)
}
pub fn parse_basic_space1<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    repeat(1.., parse_basic_space).parse_next(input)
}

pub fn parse_char<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    one_of(|c: char| {
        "!#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~".chars().any(|c2| c2==c)
    })
    .map(|c: char| BasicToken::SimpleToken(c.into()))
    .parse_next(input)
}

pub fn parse_quote<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    '"'.value(BasicToken::SimpleToken(
        BasicTokenNoPrefix::ValueQuotedString
    ))
    .parse_next(input)
}

pub fn parse_canal<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let mut tokens = vec![
        '#'.value(BasicToken::SimpleToken('#'.into()))
            .parse_next(input)?,
    ];
    // a constant, or any expression (a variable)
    tokens.append(&mut parse_command_numeric_argument.parse_next(input)?);
    Ok(tokens)
}

pub fn parse_quoted_string<'src>(
    closed: bool
) -> impl Fn(&mut &'src str) -> BasicSeveralTokensResult<'src> {
    move |input: &mut &'src str| {
        // Parse opening quote
        '"'.parse_next(input)?;

        // Collect all characters until closing quote or end of line
        let mut content_bytes = Vec::new();
        let mut actually_closed = false;

        while !input.is_empty() {
            // Check if next char is a quote (closing)
            if input.starts_with('"') {
                '"'.parse_next(input)?;
                actually_closed = true;
                break;
            }

            // Check for end of line
            if input.starts_with('\n') || input.starts_with('\r') {
                break;
            }

            // Parse and consume the next character
            let c: char = any.parse_next(input)?;
            content_bytes.push(c as u8);
        }

        // If we expected a closed string but didn't find closing quote, error
        if closed && !actually_closed {
            return Err(ErrMode::Cut(ContextError::new()));
        }

        // Create a single Comment token with the string content
        // Use actually_closed to track what was actually found
        let token = BasicToken::CommentOrString(
            BasicTokenNoPrefix::ValueQuotedString,
            content_bytes,
            actually_closed
        );

        Ok(vec![token])
    }
}

/// Parse a comma optionally surrounded by space
pub fn parse_comma<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let mut data = (
        parse_basic_space0,
        ','.map(|c: char| BasicToken::SimpleToken(c.into())),
        parse_basic_space0
    )
        .parse_next(input)?;

    data.0.push(data.1);
    data.0.append(&mut data.2);

    Ok(data.0)
}

/// Parse the Args SPC or TAB of a print expression
pub fn parse_print_arg_spc_or_tab<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (kind, open, param, close, mut space) = (
        alt((Caseless("SPC"), Caseless("TAB"))),
        '(',
        parse_decimal_value_16bits,
        ')',
        parse_basic_space0
    )
        .parse_next(input)?;

    let mut tokens = kind
        .chars()
        .map(|c| BasicToken::SimpleToken(c.to_ascii_uppercase().into()))
        .collect_vec();
    tokens.push(BasicToken::SimpleToken(open.into()));
    tokens.push(param);
    tokens.push(BasicToken::SimpleToken(close.into()));
    tokens.append(&mut space);

    Ok(tokens)
}

/// Parse using argument of a print expression
pub fn parse_print_arg_using<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (using, mut space_a, mut format, mut space_b, sep, mut space_c) = (
        Caseless("USING"),
        parse_basic_space0,
        cut_err(
            alt((
                parse_quoted_string(true), // TODO add filtering because this string is special
                parse_string_variable
            ))
            .context(StrContext::Label("FORMAT expected"))
        ),
        parse_basic_space0,
        cut_err(one_of([',', ';']).context(StrContext::Label("; or , expected"))),
        parse_basic_space0
    )
        .parse_next(input)?;

    let mut tokens = using
        .chars()
        .map(|c| BasicToken::SimpleToken(c.to_ascii_uppercase().into()))
        .collect_vec();
    tokens.append(&mut space_a);
    tokens.append(&mut format);
    tokens.append(&mut space_b);
    tokens.push(BasicToken::SimpleToken(sep.into()));
    tokens.append(&mut space_c);

    Ok(tokens)
}

pub fn parse_variable<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    alt((
        parse_string_variable,
        parse_integer_variable,
        parse_float_variable
    ))
    .parse_next(input)
}

/// `FN` before a name: a call of a `DEF FN` function. The ROM stores the `FN` token then the
/// name as a variable (`FNf(3)` is `E4 0D 00 00 E6 28 11 29`); a name starting with `fn` is
/// read so by the ROM too.
fn parse_fn_prefix<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    Ok(
        match opt((Caseless("FN"), parse_basic_space0)).parse_next(input)? {
            Some((_, spaces)) => {
                let mut tokens = vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Fn)];
                AppendToTokenList::append_to(spaces, &mut tokens);
                tokens
            },
            None => Vec::new()
        }
    )
}

/// An index of an array, or an argument of a `FN` call (a number or a string).
fn parse_variable_argument<'src>(
    is_fn: bool
) -> impl FnMut(&mut &'src str) -> BasicSeveralTokensResult<'src> {
    move |input: &mut &'src str| {
        if is_fn {
            alt((
                parse_string_expression,
                parse_numeric_expression(NumericExpressionConstraint::None)
            ))
            .parse_next(input)
        }
        else {
            parse_numeric_expression(NumericExpressionConstraint::None).parse_next(input)
        }
    }
}

pub fn parse_string_variable<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let mut tokens = parse_fn_prefix.parse_next(input)?;
    let is_fn = !tokens.is_empty();
    let name = terminated(parse_base_variable_name, '$').parse_next(input)?;

    tokens.push(variable_token(name, Some('$')));

    // Optional array indices: (expr[,expr,...])
    if opt('(').parse_next(input)?.is_some() {
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharOpenParenthesis
        ));

        let mut first_index = parse_variable_argument(is_fn).parse_next(input)?;
        tokens.append(&mut first_index);

        // Additional indices
        while let Ok((mut comma, mut next_index)) =
            (parse_comma, parse_variable_argument(is_fn)).parse_next(input)
        {
            tokens.append(&mut comma);
            tokens.append(&mut next_index);
        }

        let _ = ')'.parse_next(input)?;
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharCloseParenthesis
        ));
    }

    Ok(tokens)
}

pub fn parse_integer_variable<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let mut tokens = parse_fn_prefix.parse_next(input)?;
    let is_fn = !tokens.is_empty();
    let name = terminated(parse_base_variable_name, '%').parse_next(input)?;

    tokens.push(variable_token(name, Some('%')));

    // Optional array indices: (expr[,expr,...])
    if opt('(').parse_next(input)?.is_some() {
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharOpenParenthesis
        ));

        let mut first_index = parse_variable_argument(is_fn).parse_next(input)?;
        tokens.append(&mut first_index);

        // Additional indices
        while let Ok((mut comma, mut next_index)) =
            (parse_comma, parse_variable_argument(is_fn)).parse_next(input)
        {
            tokens.append(&mut comma);
            tokens.append(&mut next_index);
        }

        let _ = ')'.parse_next(input)?;
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharCloseParenthesis
        ));
    }

    Ok(tokens)
}

pub fn parse_float_variable<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    // An explicit `!` is a token of its own (&04, as typed on a CPC), real
    // without it being &0D (see `BasicTokenNoPrefix::for_variable_sigil`).
    let mut tokens = parse_fn_prefix.parse_next(input)?;
    let is_fn = !tokens.is_empty();
    let (name, explicit_real) = (parse_base_variable_name, opt('!')).parse_next(input)?;

    tokens.push(variable_token(name, explicit_real));

    // Optional array indices: (expr[,expr,...])
    if opt('(').parse_next(input)?.is_some() {
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharOpenParenthesis
        ));

        let mut first_index = parse_variable_argument(is_fn).parse_next(input)?;
        tokens.append(&mut first_index);

        // Additional indices
        while let Ok((mut comma, mut next_index)) =
            (parse_comma, parse_variable_argument(is_fn)).parse_next(input)
        {
            tokens.append(&mut comma);
            tokens.append(&mut next_index);
        }

        let _ = ')'.parse_next(input)?;
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharCloseParenthesis
        ));
    }

    Ok(tokens)
}

pub fn parse_base_variable_name<'src>(input: &mut &'src str) -> BasicNameResult<'src> {
    let first = one_of(('a'..='z', 'A'..='Z')).parse_next(input)?;

    // Locomotive BASIC allows variable names up to 40 characters total
    // First char is already consumed, so allow up to 39 more chars
    let next =
        opt(take_while(0.., ('a'..='z', 'A'..='Z', '0'..='9')).verify(|s: &str| s.len() <= 39))
            .parse_next(input)?;

    // TODO check that it is valid

    let mut name = String::new();
    name.push(first);
    if let Some(next) = next {
        name.push_str(next);
    }

    // Deliberately NOT uppercased. Tried once, and disproven immediately by
    // the `mandelbrot_matches_a_real_cpcs_own_save` golden test: a real
    // CPC's own saved .BAS file stores `itmax` in exactly the lowercase the
    // user typed (bytes `69 74 6d 61 f8`, not `49 54 4d 41 d8`) - the real
    // ROM's tokeniser does not fold case at all. AMSpiriT Lite's own
    // `cpclib/basicListing` endpoint answering everything uppercase is that
    // endpoint's own display-time normalisation, not evidence about the
    // stored bytes - real hardware, not a live emulator's rendered text, is
    // the actual ground truth here, and it says preserve case exactly as
    // typed.
    Ok(name)
}

/// Parse a single expression of a print
pub fn parse_print_expression<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let prefix = opt(alt((parse_print_arg_spc_or_tab, parse_print_arg_using))).parse_next(input)?;

    // If we have a SPC/TAB prefix, the following expression is optional
    // Otherwise, an expression is required
    let expr = if prefix.is_some() {
        opt(alt((
            parse_string_expression,
            parse_quoted_string(false), // Handle unclosed strings in PRINT
            parse_numeric_expression(NumericExpressionConstraint::None),
            parse_basic_value.map(|v| vec![v])
        )))
        .parse_next(input)?
    }
    else {
        Some(
            alt((
                parse_string_expression,
                parse_quoted_string(false), // Handle unclosed strings in PRINT
                parse_numeric_expression(NumericExpressionConstraint::None),
                parse_basic_value.map(|v| vec![v])
            ))
            .context(StrContext::Label("Missing expression to print"))
            .parse_next(input)?
        )
    };

    let mut tokens = prefix.unwrap_or_default();
    append_optional(&mut tokens, expr);
    Ok(tokens)
}

/// Parse a list of expressions for print
pub fn parse_print_stream_expression<'src>(
    input: &mut &'src str
) -> BasicSeveralTokensResult<'src> {
    // The very first item is optional too: `PRINT ,x` (tab to the next
    // zone, then x) has nothing before its leading comma. Confirmed
    // against gofish.bas's `print ,remca"cards remaining"`.
    let mut tokens = opt(parse_print_expression)
        .parse_next(input)?
        .unwrap_or_default();

    loop {
        // A ';'/',' separator is normally required between print items,
        // but not when a quote mark already makes the boundary
        // unambiguous on its own - either the previous item just closed a
        // quoted string, or the next one is about to open one (a bare
        // number/identifier running into another item, or into a quote,
        // still needs an explicit separator; a quote never does, on
        // either side). Confirmed against gofish.bas's `"Score: "name$`,
        // snake.bas's `"SCORE:"p`, and mines.bas's `"There are"nmines"mines."`
        // (both directions in the same line), all otherwise-unparseable
        // without this.
        let just_closed_a_string =
            matches!(tokens.last(), Some(BasicToken::CommentOrString(_, _, true)));

        let checkpoint = input.checkpoint();
        let had_sep = match one_of::<_, _, ContextError>([';', ',']).parse_next(input) {
            Ok(sep) => {
                tokens.push(BasicToken::SimpleToken(sep.into()));
                true
            },
            Err(_) => {
                input.reset(&checkpoint);
                false
            }
        };

        if !had_sep {
            let next_opens_a_string =
                peek::<_, _, ContextError, _>((cpclib_common::winnow::ascii::space0, '"'))
                    .parse_next(input)
                    .is_ok();

            if !just_closed_a_string && !next_opens_a_string {
                break;
            }
            // `PRINT "x" ELSE ...`: ELSE ends the print list here, and
            // must not be swallowed as if it were a bare variable named
            // "else" the way any other identifier-shaped word would be -
            // there is no separator to stop it otherwise. The space before
            // ELSE (almost always present - "x" ELSE, not "x"ELSE) has to
            // be skipped before checking, or this peek looks at the space
            // itself and never actually matches.
            let followed_by_else = peek::<_, _, ContextError, _>((
                cpclib_common::winnow::ascii::space0::<_, ContextError>,
                Caseless("ELSE"),
                cpclib_common::winnow::combinator::not(one_of((
                    'a'..='z',
                    'A'..='Z',
                    '0'..='9',
                    '_'
                )))
            ))
            .parse_next(input)
            .is_ok();
            if followed_by_else {
                break;
            }
        }

        let mut space = parse_basic_space0.parse_next(input)?;
        tokens.append(&mut space);

        match opt(parse_print_expression).parse_next(input)? {
            Some(mut expr) => tokens.append(&mut expr),
            None => break
        }
    }

    Ok(tokens)
}

/// Parse a complete and valid print expression
pub fn parse_print<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    // print keyword
    let _ = Caseless("PRINT").parse_next(input)?;

    // Ensure PRINT is followed by space, colon, end-of-line, or special chars (not part of a longer identifier)
    peek(alt((
        alt((
            ' '.void(),
            '\t'.void(),
            ':'.void(),
            '\n'.void(),
            '\r'.void(),
            '"'.void(), // a string
            '#'.void(), // stream number
            '$'.void(), // function like STRING$
            '('.void()  // parenthesized expression
        )),
        eof.void()
    )))
    .parse_next(input)?;

    // space after keyword
    let space = parse_basic_space0.parse_next(input)?;
    let mut tokens =
        construct_token_list!(BasicToken::SimpleToken(BasicTokenNoPrefix::Print), space);

    // canal and space
    let canal = opt(parse_canal).parse_next(input)?;
    if let Some(mut canal) = canal {
        tokens.append(&mut canal);
        // `PRINT #8` alone is a new line sent to the stream
        if peek((
            parse_basic_space0,
            alt((
                one_of([':', '\'', '\r', '\n']).void(),
                Caseless("ELSE").void(),
                eof.void()
            ))
        ))
        .parse_next(input)
        .is_ok()
        {
            return Ok(tokens);
        }
        let mut comma = parse_comma.parse_next(input)?;
        tokens.append(&mut comma);
    }

    // list of expressions
    let exprs = opt(parse_print_stream_expression).parse_next(input)?;
    append_optional(&mut tokens, exprs);
    Ok(tokens)
}

// Note: parse_call generated by macro above
// TODO implement optional arguments list for CALL

pub fn parse_run<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, fname) = (
        Caseless("RUN"),
        parse_basic_space0,
        opt(parse_quoted_string(false))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Run),
        space,
        fname
    ))
}

pub fn parse_input<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("INPUT").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        ';'.void(), // Allow INPUT; format (no carriage return)
        '"'.void(), // Allow INPUT"string",var format
        '#'.void(), // Allow INPUT#channel format
        eof.void()
    )))
    .parse_next(input)?;

    // Parse optional spaces and semicolon (to suppress carriage return)
    let (space_a, suppress_cr): (_, _) = (parse_basic_space0, opt(';')).parse_next(input)?;

    // Parse optional spaces after semicolon
    let mut space_after_cr = parse_basic_space0.parse_next(input)?;

    // Parse optional channel
    let (canal, mut space_after_canal): (_, _) =
        (opt(parse_canal), parse_basic_space0).parse_next(input)?;

    // Parse optional comma after channel (if channel is present)
    let (channel_sep, mut space_after_sep) = if canal.is_some() {
        let sep = opt(',').parse_next(input)?;
        let space = parse_basic_space0.parse_next(input)?;
        (sep, space)
    }
    else {
        (None, Vec::new())
    };

    // Parse optional prompt string with its separator
    // Format: [<string> <separator>] where separator is ; or ,
    let (prompt_string, prompt_sep, mut space_after_prompt) =
        if let Ok(string) = parse_quoted_string(true).parse_next(input) {
            let (_sp1, sep, sp2): (_, _, _) = (
                parse_basic_space0,
                opt(one_of([';', ','])),
                parse_basic_space0
            )
                .parse_next(input)?;
            (Some(string), sep, sp2)
        }
        else {
            (None, None, Vec::new())
        };

    // Parse variable list (at least one variable required)
    // Format: <variable> [<separator> <variable>]*
    let first_var = parse_variable.parse_next(input)?;
    let more_vars: Vec<_> = repeat(
        0..,
        (
            parse_basic_space0,
            one_of([';', ',']),
            parse_basic_space0,
            parse_variable
        )
    )
    .parse_next(input)?;

    let mut res =
        construct_token_list!(BasicToken::SimpleToken(BasicTokenNoPrefix::Input), space_a);
    if let Some(cr) = suppress_cr {
        res.push(BasicToken::SimpleToken(cr.into()));
    }
    res.append(&mut space_after_cr);
    append_optional(&mut res, canal);
    res.append(&mut space_after_canal);

    if let Some(sep) = channel_sep {
        res.push(BasicToken::SimpleToken(sep.into()));
    }
    res.append(&mut space_after_sep);

    // Add prompt string if present
    if let Some(mut string) = prompt_string {
        res.append(&mut string);
        if let Some(sep) = prompt_sep {
            res.push(BasicToken::SimpleToken(sep.into()));
        }
        res.append(&mut space_after_prompt);
    }

    // Add first variable
    res.append(&mut first_var.clone());

    // Add remaining variables with their separators
    for mut arg in more_vars.into_iter() {
        res.append(&mut arg.0);
        res.push(BasicToken::SimpleToken(arg.1.into()));
        res.append(&mut arg.2);
        res.append(&mut arg.3);
    }

    Ok(res)
}

// TODO add the missing chars
// pub fn parse_char<'src>(input:&mut &'src str) -> BasicOneTokenResult<'src>{
// map(
// alt((
// alt((
// map(char(' '), |_| BasicTokenNoPrefix::CharSpace),
// map(char('A'), |_| BasicTokenNoPrefix::CharUpperA),
// map(char('B'), |_| BasicTokenNoPrefix::CharUpperB),
// map(char('C'), |_| BasicTokenNoPrefix::CharUpperC),
// map(char('D'), |_| BasicTokenNoPrefix::CharUpperD),
// map(char('E'), |_| BasicTokenNoPrefix::CharUpperE),
// map(char('F'), |_| BasicTokenNoPrefix::CharUpperF),
// map(char('G'), |_| BasicTokenNoPrefix::CharUpperG),
// map(char('H'), |_| BasicTokenNoPrefix::CharUpperH),
// map(char('I'), |_| BasicTokenNoPrefix::CharUpperI),
// map(char('J'), |_| BasicTokenNoPrefix::CharUpperJ),
// map(char('K'), |_| BasicTokenNoPrefix::CharUpperK),
// map(char('L'), |_| BasicTokenNoPrefix::CharUpperL),
// map(char('M'), |_| BasicTokenNoPrefix::CharUpperM),
// map(char('N'), |_| BasicTokenNoPrefix::CharUpperN),
// map(char('O'), |_| BasicTokenNoPrefix::CharUpperO),
// map(char('P'), |_| BasicTokenNoPrefix::CharUpperP),
// map(char('Q'), |_| BasicTokenNoPrefix::CharUpperQ),
// map(char('R'), |_| BasicTokenNoPrefix::CharUpperR)
// )),
// alt((
// map(char('S'), |_| BasicTokenNoPrefix::CharUpperS),
// map(char('T'), |_| BasicTokenNoPrefix::CharUpperT),
// map(char('U'), |_| BasicTokenNoPrefix::CharUpperU),
// map(char('V'), |_| BasicTokenNoPrefix::CharUpperV),
// map(char('W'), |_| BasicTokenNoPrefix::CharUpperW),
// map(char('X'), |_| BasicTokenNoPrefix::CharUpperX),
// map(char('Y'), |_| BasicTokenNoPrefix::CharUpperY),
// map(char('Z'), |_| BasicTokenNoPrefix::CharUpperZ)
// )),
// alt((
// map(char('a'), |_| BasicTokenNoPrefix::CharLowerA),
// map(char('b'), |_| BasicTokenNoPrefix::CharLowerB),
// map(char('c'), |_| BasicTokenNoPrefix::CharLowerC),
// map(char('d'), |_| BasicTokenNoPrefix::CharLowerD),
// map(char('e'), |_| BasicTokenNoPrefix::CharLowerE),
// map(char('f'), |_| BasicTokenNoPrefix::CharLowerF),
// map(char('g'), |_| BasicTokenNoPrefix::CharLowerG),
// map(char('h'), |_| BasicTokenNoPrefix::CharLowerH),
// map(char('i'), |_| BasicTokenNoPrefix::CharLowerI),
// map(char('j'), |_| BasicTokenNoPrefix::CharLowerJ),
// map(char('k'), |_| BasicTokenNoPrefix::CharLowerK),
// map(char('l'), |_| BasicTokenNoPrefix::CharLowerL),
// map(char('m'), |_| BasicTokenNoPrefix::CharLowerM),
// map(char('n'), |_| BasicTokenNoPrefix::CharLowerN),
// map(char('o'), |_| BasicTokenNoPrefix::CharLowerO)
// )),
// alt((
// map(char('p'), |_| BasicTokenNoPrefix::CharLowerP),
// map(char('q'), |_| BasicTokenNoPrefix::CharLowerQ),
// map(char('r'), |_| BasicTokenNoPrefix::CharLowerR),
// map(char('s'), |_| BasicTokenNoPrefix::CharLowerS),
// map(char('t'), |_| BasicTokenNoPrefix::CharLowerT),
// map(char('u'), |_| BasicTokenNoPrefix::CharLowerU),
// map(char('v'), |_| BasicTokenNoPrefix::CharLowerV),
// map(char('w'), |_| BasicTokenNoPrefix::CharLowerW),
// map(char('x'), |_| BasicTokenNoPrefix::CharLowerX),
// map(char('y'), |_| BasicTokenNoPrefix::CharLowerY),
// map(char('z'), |_| BasicTokenNoPrefix::CharLowerZ)
// ))
// )),
// |token| BasicToken::SimpleToken(token)
// )(input)
// }

/// CLS [#stream]
pub fn parse_cls<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, canal) =
        (Caseless("CLS"), parse_basic_space0, opt(parse_canal)).parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Cls),
        space,
        canal
    ))
}

/// LOCATE [#stream,] x, y
pub fn parse_locate<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, canal_and_comma, x_coord, comma2, y_coord) = (
        Caseless("LOCATE"),
        parse_basic_space0,
        opt((parse_canal, parse_comma)),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X coordinate expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y coordinate expected"))
        )
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Locate),
        space_a,
        canal_and_comma,
        x_coord,
        comma2,
        y_coord
    ))
}

// Simple keyword parsers generated by macro
simple_keyword_parser!(parse_return, "RETURN", Return);
simple_keyword_parser!(parse_end, "END", End);
simple_keyword_parser!(parse_stop, "STOP", Stop);

// Keyword + expression parsers generated by macro (Phase 3)
keyword_expr_parser!(
    parse_mode,
    "MODE",
    Mode,
    NumericExpressionConstraint::AssignmentValue,
    "MODE value expected (0-3)"
);
/// GOTO/GOSUB's target: a bare decimal line number literal uses the
/// dedicated `LineNumber` token, not the generic decimal-integer one -
/// confirmed against a real CPC's own save of `GOTO 10`, which encodes
/// &1e, not the &1a this crate previously emitted (the exact, otherwise
/// invisible byte responsible for a real "Syntax error" on a program with
/// no variables at all to blame instead). A computed target (a variable or
/// a longer expression) has no fixed line number to tag at tokenisation
/// time and falls back to the ordinary `Integer`-constrained expression.
pub fn parse_line_number_expression<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    alt((
        terminated(
            dec_u16_inner,
            // `,` too: ON ... GOTO/GOSUB's targets are comma-separated, and
            // every one but the last is followed by a comma, not a
            // statement/line boundary - missing this made every target but
            // the last silently fall through to the generic 16-bit form,
            // confirmed against a real CPC's own re-save of magic8b.bas's
            // `ON q GOSUB 100,110,...,290`.
            peek(alt((
                eof.void(),
                one_of((' ', '\t', ':', '\r', '\n', ',')).void()
            )))
        )
        .map(|val| {
            vec![BasicToken::Constant(
                BasicTokenNoPrefix::LineNumber,
                BasicValue::new_integer(val as i16)
            )]
        }),
        parse_numeric_expression(NumericExpressionConstraint::Integer)
    ))
    .parse_next(input)
}

macro_rules! keyword_line_number_parser {
    ($fn_name:ident, $keyword:expr, $token:ident, $error_msg:expr) => {
        #[doc = concat!("Parse ", $keyword, " keyword followed by a line number")]
        pub fn $fn_name<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
            let (_, space, expr) = (
                Caseless($keyword),
                parse_basic_space1,
                cut_err(parse_line_number_expression.context(StrContext::Label($error_msg)))
            )
                .parse_next(input)?;

            Ok(construct_token_list!(
                BasicToken::SimpleToken(BasicTokenNoPrefix::$token),
                space,
                expr
            ))
        }
    };
}

keyword_line_number_parser!(parse_goto, "GOTO", Goto, "Line number expected");
keyword_line_number_parser!(parse_gosub, "GOSUB", Gosub, "Line number expected");
keyword_expr_parser!(
    parse_error,
    "ERROR",
    Error,
    NumericExpressionConstraint::None,
    "Error code expected"
);
keyword_expr_parser!(
    parse_call,
    "CALL",
    Call,
    NumericExpressionConstraint::None,
    "Address expected"
);
// FILL ink - had no parser at all, so any use of it was an unparseable
// program (confirmed against yingyang.bas's `fill 1`).
keyword_expr_parser!(
    parse_fill,
    "FILL",
    Fill,
    NumericExpressionConstraint::None,
    "Ink expected"
);

/// INK pen, color1 [, color2]
/// Numeric argument of a command that the ROM accepts as any numeric expression
/// (variables, functions, operators...). A bare integer literal keeps the strict
/// `Integer` tokenisation; anything more complex falls back to the general form.
/// A numeric argument of a statement: the ROM evaluates any numeric expression
/// there and rounds it, so a real variable is as good as an integer constant.
fn parse_command_numeric_argument<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let checkpoint = input.checkpoint();
    if let Ok(tokens) = terminated(
        parse_numeric_expression(NumericExpressionConstraint::Integer),
        peek(alt((
            one_of([',', ' ', '\t', ':', '\r', '\n']).void(),
            eof.void()
        )))
    )
    .parse_next(input)
    {
        return Ok(tokens);
    }
    input.reset(&checkpoint);
    parse_numeric_expression(NumericExpressionConstraint::None).parse_next(input)
}

pub fn parse_ink<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, pen, comma1, color1, opt_color2) = (
        Caseless("INK"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Pen number expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Color expected"))),
        opt((parse_comma, parse_command_numeric_argument))
    )
        .parse_next(input)?;

    let res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Ink),
        space_a,
        pen,
        comma1,
        color1,
        opt_color2
    );
    Ok(res)
}

/// BORDER color [, color]
pub fn parse_border<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, color1, opt_color2) = (
        Caseless("BORDER"),
        parse_basic_space1,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Color expected"))
        ),
        opt((
            parse_comma,
            parse_numeric_expression(NumericExpressionConstraint::None)
        ))
    )
        .parse_next(input)?;

    let res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Border),
        space_a,
        color1,
        opt_color2
    );
    Ok(res)
}

/// PEN [#stream,] color
pub fn parse_pen<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, canal, space_b, color) = (
        Caseless("PEN"),
        parse_basic_space0,
        opt((parse_canal, parse_comma)),
        parse_basic_space0,
        parse_numeric_expression(NumericExpressionConstraint::None)
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Pen),
        space_a,
        canal,
        space_b,
        color
    ))
}

/// PAPER [#stream,] color
pub fn parse_paper<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, canal, space_b, color) = (
        Caseless("PAPER"),
        parse_basic_space0,
        opt((parse_canal, parse_comma)),
        parse_basic_space0,
        parse_numeric_expression(NumericExpressionConstraint::None)
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Paper),
        space_a,
        canal,
        space_b,
        color
    ))
}

/// FOR variable = start TO end [STEP increment]
pub fn parse_for<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("FOR").parse_next(input)?;
    let space_a = parse_basic_space1.parse_next(input)?;
    let var = cut_err(parse_variable.context(StrContext::Label("Variable expected")))
        .parse_next(input)?;
    let space_b = parse_basic_space0.parse_next(input)?;
    // `FOR var = start ...` is itself an assignment (it initialises the
    // loop variable) - a real CPC's own tokenisation of `FOR py=0 TO 199
    // STEP 2` uses the dedicated Equal token for '=' and the compact
    // literal encodings for 0/199/2, exactly like a plain `LET`, for all
    // three of start/end/step - not just start.
    let _eq = cut_err('='.context(StrContext::Label("= expected"))).parse_next(input)?;
    let mut space_c = parse_basic_space0.parse_next(input)?;
    let mut start_val = cut_err(
        parse_numeric_expression(NumericExpressionConstraint::AssignmentValue)
            .context(StrContext::Label("Start value expected"))
    )
    .parse_next(input)?;
    let mut space_d = parse_basic_space1.parse_next(input)?;
    let _ = cut_err(Caseless("TO").context(StrContext::Label("TO expected"))).parse_next(input)?;
    let mut space_e = parse_basic_space1.parse_next(input)?;
    let mut end_val = cut_err(
        parse_numeric_expression(NumericExpressionConstraint::AssignmentValue)
            .context(StrContext::Label("End value expected"))
    )
    .parse_next(input)?;
    let step_part = opt((
        parse_basic_space1,
        Caseless("STEP"),
        parse_basic_space1,
        parse_numeric_expression(NumericExpressionConstraint::AssignmentValue)
    ))
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::For),
        space_a,
        var,
        space_b
    );
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Equal));
    res.append(&mut space_c);
    res.append(&mut start_val);
    res.append(&mut space_d);
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::To));
    res.append(&mut space_e);
    res.append(&mut end_val);
    if let Some((mut space_f, _, mut space_g, mut step_val)) = step_part {
        res.append(&mut space_f);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Step));
        res.append(&mut space_g);
        res.append(&mut step_val);
    }
    Ok(res)
}

/// NEXT [variable]
pub fn parse_next<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_var) =
        (Caseless("NEXT"), parse_basic_space0, opt(parse_variable)).parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Next),
        space,
        opt_var
    ))
}

/// IF condition THEN statements [ELSE statements]
pub fn parse_if<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, condition, space_b, _, mut space_c) = (
        Caseless("IF"),
        parse_basic_space1,
        cut_err(parse_general_expression.context(StrContext::Label("Condition expected"))),
        parse_basic_space1,
        cut_err(Caseless("THEN").context(StrContext::Label("THEN expected"))),
        parse_basic_space0
    )
        .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::If),
        space_a,
        condition,
        space_b
    );
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Then));
    res.append(&mut space_c);

    // Check if there's a line number after THEN (IF...THEN line_number form)
    //
    // No separate `Goto` marker is inserted here, and the target uses
    // `parse_line_number_expression` (the same dedicated-LineNumber-token
    // parser `GOTO`/`GOSUB` already use, real-hardware-verified against
    // hello.bas's own "GOTO 10") rather than a generic numeric expression -
    // an earlier version of this parser inserted a synthetic `Goto`
    // SimpleToken and used the generic form instead. That was never
    // actually verified against real hardware for this specific
    // construct - the one real-hardware fixture with an implicit
    // THEN-linenum (mandelbrot's own line 65) was never independently
    // confirmed to have triggered a real "Syntax error" retype the way
    // every other bug this crate has fixed was (see e866270b's own
    // commit message ruling out MODE's argument on the exact same
    // reasoning: a line that never errors is never retyped, so its bytes
    // may just be this crate's own prior, unverified guess carried
    // through unchanged) - and it directly produced the wrong rendering
    // reported live against 1984js (a true ROM emulator): the synthesised
    // "GO TO" text that `BasicLine`'s own `Display` used to special-case
    // for exactly this byte shape doesn't belong there at all once the
    // shape itself is fixed to match what `GOTO`/`GOSUB` already use.
    let checkpoint = input.checkpoint();
    if let Ok(mut line_num) = parse_line_number_expression.parse_next(input) {
        // This is IF condition THEN line_number (implicit GOTO)
        res.append(&mut line_num);

        // Check for ELSE after the line number
        let else_checkpoint = input.checkpoint();
        if let Ok((mut else_space1, _, mut else_space2)) =
            (parse_basic_space0, Caseless("ELSE"), parse_basic_space0).parse_next(input)
        {
            res.append(&mut else_space1);
            res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Else));
            res.append(&mut else_space2);

            // Check if ELSE also has a line number (ELSE line_number form)
            // Only if the next character is a digit (to avoid consuming variable names)
            let line_num_checkpoint = input.checkpoint();
            let starts_with_digit = input
                .trim_start()
                .chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false);
            input.reset(&line_num_checkpoint);

            if starts_with_digit {
                if let Ok(mut else_line_num) = parse_line_number_expression.parse_next(input) {
                    res.append(&mut else_line_num);
                }
                else {
                    // Parse the instruction
                    match parse_instruction(input) {
                        Ok(mut else_instr) => {
                            res.append(&mut else_instr);
                        },
                        Err(_) => {
                            // No instruction after ELSE, that's ok
                        }
                    }
                }
            }
            else {
                // ELSE is followed by an instruction (like GOTO or assignment)
                // Parse the instruction
                match parse_instruction(input) {
                    Ok(mut else_instr) => {
                        res.append(&mut else_instr);
                    },
                    Err(_) => {
                        // No instruction after ELSE, that's ok
                    }
                }
            }
        }
        else {
            input.reset(&else_checkpoint);
        }

        return Ok(res);
    }
    input.reset(&checkpoint);

    // Check if there's an instruction after THEN
    let checkpoint = input.checkpoint();
    let is_eol_or_else = input.trim_start().is_empty()
        || input.trim_start().starts_with('\n')
        || input.trim_start().starts_with('\r')
        || input.trim_start().to_uppercase().starts_with("ELSE");
    input.reset(&checkpoint);

    if !is_eol_or_else {
        // Parse multiple instructions separated by colons in THEN clause
        loop {
            // Check if we hit ELSE
            let else_checkpoint = input.checkpoint();
            if opt((parse_basic_space0, Caseless::<&str>("ELSE")))
                .parse_next(input)?
                .is_some()
            {
                input.reset(&else_checkpoint);
                break;
            }
            input.reset(&else_checkpoint);

            // Try to parse an instruction
            match parse_instruction(input) {
                Ok(mut instr) => {
                    res.append(&mut instr);

                    // Check for colon separator
                    let sep_checkpoint = input.checkpoint();
                    let mut space_before = parse_basic_space0.parse_next(input)?;
                    if opt(':').parse_next(input)?.is_some() {
                        res.append(&mut space_before);
                        res.push(BasicToken::SimpleToken(
                            BasicTokenNoPrefix::StatementSeparator
                        ));
                        let mut space_after = parse_basic_space0.parse_next(input)?;
                        res.append(&mut space_after);
                        // Continue to next statement
                    }
                    else {
                        input.reset(&sep_checkpoint);
                        break;
                    }
                },
                Err(_) => break
            }
        }

        // Now handle ELSE clause if present
        let else_checkpoint = input.checkpoint();
        if let Ok((mut else_space1, _, mut else_space2)) =
            (parse_basic_space0, Caseless("ELSE"), parse_basic_space0).parse_next(input)
        {
            res.append(&mut else_space1);
            res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Else));
            res.append(&mut else_space2);

            // Check if ELSE has a line number (ELSE line_number form)
            // Only if the next character is a digit (to avoid consuming variable names)
            let line_num_checkpoint = input.checkpoint();
            let starts_with_digit = input
                .trim_start()
                .chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false);
            input.reset(&line_num_checkpoint);

            if starts_with_digit {
                if let Ok(mut else_line_num) =
                    parse_numeric_expression(NumericExpressionConstraint::Integer).parse_next(input)
                {
                    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Goto));
                    res.append(&mut else_line_num);
                }
            }
            else {
                // Parse multiple instructions in ELSE clause
                while let Ok(mut else_instr) = parse_instruction(input) {
                    res.append(&mut else_instr);

                    // Check for colon separator
                    let sep_checkpoint = input.checkpoint();
                    let mut space_before = parse_basic_space0.parse_next(input)?;
                    if opt(':').parse_next(input)?.is_some() {
                        res.append(&mut space_before);
                        res.push(BasicToken::SimpleToken(
                            BasicTokenNoPrefix::StatementSeparator
                        ));
                        let mut space_after = parse_basic_space0.parse_next(input)?;
                        res.append(&mut space_after);
                        // Continue to next statement
                    }
                    else {
                        input.reset(&sep_checkpoint);
                        break;
                    }
                }
            }
        }
        else {
            input.reset(&else_checkpoint);
        }
    }

    Ok(res)
}

/// ELSE (part of IF statement)
pub fn parse_else<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    Caseless("ELSE")
        .map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Else)])
        .parse_next(input)
}

/// WHILE condition
pub fn parse_while<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, condition) = (
        Caseless("WHILE"),
        parse_basic_space1,
        cut_err(parse_general_expression.context(StrContext::Label("Condition expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::While),
        space,
        condition
    ))
}

simple_keyword_parser!(parse_wend, "WEND", Wend);

/// DRAW x, y [, [ink] [, mode]]
pub fn parse_draw<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DRAW").parse_next(input)?;
    peek_keyword_end(input)?;

    let (space_a, x, comma1, y, opt_params) = (
        parse_basic_space0,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X coordinate expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y coordinate expected"))
        ),
        opt((
            parse_comma,
            opt(parse_numeric_expression(
                NumericExpressionConstraint::Integer
            )),
            opt((parse_comma, parse_command_numeric_argument))
        ))
    )
        .parse_next(input)?;

    Ok(if let Some((comma2, opt_ink, opt_mode)) = opt_params {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Draw),
            space_a,
            x,
            comma1,
            y,
            comma2,
            opt_ink,
            opt_mode
        )
    }
    else {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Draw),
            space_a,
            x,
            comma1,
            y
        )
    })
}

/// DRAWR xr, yr [, [ink] [, mode]]
pub fn parse_drawr<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DRAWR").parse_next(input)?;
    peek_keyword_end(input)?;

    let (space_a, x, comma1, y, opt_params) = (
        parse_basic_space0,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X offset expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y offset expected"))
        ),
        opt((
            parse_comma,
            opt(parse_numeric_expression(
                NumericExpressionConstraint::Integer
            )),
            opt((parse_comma, parse_command_numeric_argument))
        ))
    )
        .parse_next(input)?;

    Ok(if let Some((comma2, opt_ink, opt_mode)) = opt_params {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Drawr),
            space_a,
            x,
            comma1,
            y,
            comma2,
            opt_ink,
            opt_mode
        )
    }
    else {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Drawr),
            space_a,
            x,
            comma1,
            y
        )
    })
}

/// MOVE x, y [, [ink] [, mode]]
pub fn parse_move<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("MOVE").parse_next(input)?;
    peek_keyword_end(input)?;

    let (space_a, x, comma1, y, opt_params) = (
        parse_basic_space0,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X coordinate expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y coordinate expected"))
        ),
        opt((
            parse_comma,
            opt(parse_numeric_expression(
                NumericExpressionConstraint::Integer
            )),
            opt((parse_comma, parse_command_numeric_argument))
        ))
    )
        .parse_next(input)?;

    Ok(if let Some((comma2, opt_ink, opt_mode)) = opt_params {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Move),
            space_a,
            x,
            comma1,
            y,
            comma2,
            opt_ink,
            opt_mode
        )
    }
    else {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Move),
            space_a,
            x,
            comma1,
            y
        )
    })
}

/// MOVER xr, yr [, [ink] [, mode]]
pub fn parse_mover<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, x, comma1, y, opt_params) = (
        Caseless("MOVER"),
        parse_basic_space1,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X offset expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y offset expected"))
        ),
        opt((
            parse_comma,
            opt(parse_numeric_expression(
                NumericExpressionConstraint::Integer
            )),
            opt((parse_comma, parse_command_numeric_argument))
        ))
    )
        .parse_next(input)?;

    Ok(if let Some((comma2, opt_ink, opt_mode)) = opt_params {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Mover),
            space_a,
            x,
            comma1,
            y,
            comma2,
            opt_ink,
            opt_mode
        )
    }
    else {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Mover),
            space_a,
            x,
            comma1,
            y
        )
    })
}

/// PLOT x, y [, [ink] [, mode]]
pub fn parse_plot<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, x, comma1, y, opt_params) = (
        Caseless("PLOT"),
        parse_basic_space1,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X coordinate expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y coordinate expected"))
        ),
        opt((
            parse_comma,
            opt(parse_numeric_expression(NumericExpressionConstraint::None)),
            opt((
                parse_comma,
                parse_numeric_expression(NumericExpressionConstraint::None)
            ))
        ))
    )
        .parse_next(input)?;

    Ok(if let Some((comma2, opt_ink, opt_mode)) = opt_params {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Plot),
            space_a,
            x,
            comma1,
            y,
            comma2,
            opt_ink,
            opt_mode
        )
    }
    else {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Plot),
            space_a,
            x,
            comma1,
            y
        )
    })
}

/// PLOTR xr, yr [, [ink] [, mode]]
pub fn parse_plotr<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, x, comma1, y, opt_params) = (
        Caseless("PLOTR"),
        parse_basic_space1,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X offset expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y offset expected"))
        ),
        opt((
            parse_comma,
            opt(parse_numeric_expression(
                NumericExpressionConstraint::Integer
            )),
            opt((parse_comma, parse_command_numeric_argument))
        ))
    )
        .parse_next(input)?;

    Ok(if let Some((comma2, opt_ink, opt_mode)) = opt_params {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Plotr),
            space_a,
            x,
            comma1,
            y,
            comma2,
            opt_ink,
            opt_mode
        )
    }
    else {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Plotr),
            space_a,
            x,
            comma1,
            y
        )
    })
}

/// DATA value1 [, value2, ...]
pub fn parse_data<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DATA").parse_next(input)?;
    peek_keyword_end.parse_next(input)?;

    // The ROM keeps a DATA's items as typed - READ parses them when it
    // reads them: every character up to a `:` outside quotes or the end of
    // the line (`DATA 1,2,300` stores `8C 20 31 2C 32 2C 33 30 30`).
    let mut quoted = false;
    let length = input
        .char_indices()
        .find(|&(_, c)| {
            if c == '"' {
                quoted = !quoted;
            }
            c == '\n' || c == '\r' || (!quoted && c == ':')
        })
        .map_or(input.len(), |(index, _)| index);
    let raw = input.next_slice(length);

    Ok(vec![BasicToken::CommentOrString(
        BasicTokenNoPrefix::Data,
        raw.as_bytes().to_vec(),
        false
    )])
}

/// READ variable [, variable, ...]
pub fn parse_read<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, first_var, rest_vars) = (
        Caseless("READ"),
        parse_basic_space1,
        cut_err(parse_variable.context(StrContext::Label("Variable expected"))),
        repeat::<_, _, Vec<_>, _, _>(0.., (parse_comma, parse_variable))
    )
        .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Read),
        space_a,
        first_var
    );
    for (comma, var) in rest_vars {
        AppendToTokenList::append_to(comma, &mut res);
        AppendToTokenList::append_to(var, &mut res);
    }
    Ok(res)
}

/// RESTORE [line]
pub fn parse_restore<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_line) = (
        Caseless("RESTORE"),
        parse_basic_space0,
        opt(parse_numeric_expression(
            NumericExpressionConstraint::Integer
        ))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Restore),
        space,
        opt_line
    ))
}

/// DIM array(size) [, array(size), ...]
pub fn parse_dim<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DIM").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space = parse_basic_space1.parse_next(input)?;

    // Parse array declaration: name(dim1[,dim2,...])
    let mut parse_array_decl = |input: &mut &'src str| {
        // Parse base name
        let var_name = parse_base_variable_name.parse_next(input)?;

        // Parse optional type suffix ($, %, !)
        let type_suffix = opt(one_of(['$', '%', '!'])).parse_next(input)?;
        let var_name = variable_token(var_name, type_suffix);

        let _ = '('.parse_next(input)?;
        let mut dim1 =
            parse_numeric_expression(NumericExpressionConstraint::None).parse_next(input)?;
        let mut extra_dims: Vec<Vec<BasicToken>> = repeat(
            0..,
            (
                parse_comma,
                parse_numeric_expression(NumericExpressionConstraint::None)
            )
                .map(|(mut c, mut d)| {
                    let mut tokens = vec![];
                    tokens.append(&mut c);
                    tokens.append(&mut d);
                    tokens
                })
        )
        .parse_next(input)?;
        let _ = ')'.parse_next(input)?;

        let mut tokens = vec![var_name];
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharOpenParenthesis
        ));
        tokens.append(&mut dim1);
        for other in &mut extra_dims {
            tokens.append(other);
        }
        tokens.push(BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharCloseParenthesis
        ));
        Ok(tokens)
    };

    // Parse first array
    let first_array = parse_array_decl.parse_next(input)?;

    // Parse optional additional arrays
    let rest_arrays: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_array_decl).map(|(mut c, mut arr)| {
            let mut tokens = vec![];
            tokens.append(&mut c);
            tokens.append(&mut arr);
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Dim),
        space,
        first_array
    );
    for other in rest_arrays {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

/// POKE address, value
pub fn parse_poke<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, address, comma, value) = (
        Caseless("POKE"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Address expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Value expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Poke),
        space_a,
        address,
        comma,
        value
    ))
}

/// OUT port, value
pub fn parse_out<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, port, comma, value) = (
        Caseless("OUT"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Port expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Value expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Out),
        space_a,
        port,
        comma,
        value
    ))
}

/// LOAD filename [, address]
pub fn parse_load<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, filename, opt_address) = (
        Caseless("LOAD"),
        parse_basic_space0,
        cut_err(parse_quoted_string(true).context(StrContext::Label("Filename expected"))),
        opt((parse_comma, parse_command_numeric_argument))
    )
        .parse_next(input)?;

    let res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Load),
        space_a,
        filename,
        opt_address
    );
    Ok(res)
}

/// SAVE filename [, type, ...]
pub fn parse_save<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, filename) = (
        Caseless("SAVE"),
        parse_basic_space0,
        cut_err(parse_quoted_string(true).context(StrContext::Label("Filename expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Save),
        space_a,
        filename
    ))
}

simple_keyword_parser!(parse_new, "NEW", New);

/// CLEAR
pub fn parse_clear<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_input) = (
        Caseless("CLEAR"),
        parse_basic_space0,
        opt(Caseless("INPUT").map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Input)]))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Clear),
        space,
        opt_input
    ))
}

simple_keyword_parser!(parse_deg, "DEG", Deg);
simple_keyword_parser!(parse_rad, "RAD", Rad);

/// RANDOMIZE [seed]
pub fn parse_randomize<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_seed) = (
        Caseless("RANDOMIZE"),
        parse_basic_space0,
        opt(parse_numeric_expression(NumericExpressionConstraint::None))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Randomize),
        space,
        opt_seed
    ))
}

/// SOUND channel, period, duration [, volume [, volume envelope [, tone
/// envelope [, noise period]]]]
pub fn parse_sound<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("SOUND").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let (space_a, channel, comma1, period, comma2, duration) = (
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Channel expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Period expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Duration expected")))
    )
        .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Sound),
        space_a,
        channel,
        comma1,
        period,
        comma2,
        duration
    );
    // Optional 4th parameter: volume
    if let Ok((mut comma3, mut volume)) =
        (parse_comma, parse_command_numeric_argument).parse_next(input)
    {
        res.append(&mut comma3);
        res.append(&mut volume);

        // Optional 5th parameter: volume_envelope
        if let Ok((mut comma4, mut vol_env)) =
            (parse_comma, parse_command_numeric_argument).parse_next(input)
        {
            res.append(&mut comma4);
            res.append(&mut vol_env);

            // Optional 6th parameter: tone_envelope
            if let Ok((mut comma5, mut tone_env)) =
                (parse_comma, parse_command_numeric_argument).parse_next(input)
            {
                res.append(&mut comma5);
                res.append(&mut tone_env);

                // Optional 7th parameter: noise period
                if let Ok((mut comma6, mut noise)) =
                    (parse_comma, parse_command_numeric_argument).parse_next(input)
                {
                    res.append(&mut comma6);
                    res.append(&mut noise);
                }
            }
        }
    }

    Ok(res)
}

/// ON expression GOTO line1 [, line2, ...]
/// ON expression GOTO/GOSUB line1 [, line2, ...]
pub fn parse_on_goto_gosub<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, expr, space_b) = (
        Caseless("ON"),
        parse_basic_space1,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Expression expected"))
        ),
        parse_basic_space1
    )
        .parse_next(input)?;

    // Check if it's GOTO or GOSUB
    let is_goto = alt((
        Caseless("GOTO").map(|_| true),
        Caseless("GOSUB").map(|_| false)
    ))
    .parse_next(input)?;

    let (space_c, first_line) = (
        parse_basic_space1,
        cut_err(parse_line_number_expression.context(StrContext::Label("Line number expected")))
    )
        .parse_next(input)?;

    // Parse optional additional line numbers
    let rest_lines: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_line_number_expression).map(|(mut c, mut line)| {
            let mut tokens = vec![];
            tokens.append(&mut c);
            tokens.append(&mut line);
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::On),
        space_a,
        expr,
        space_b,
        vec![BasicToken::SimpleToken(if is_goto {
            BasicTokenNoPrefix::Goto
        }
        else {
            BasicTokenNoPrefix::Gosub
        })],
        space_c,
        first_line
    );
    for other in rest_lines {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

/// ON ERROR GOTO line, as the ROM stores it: `ON` `ERROR` `GOTO` line, or
/// the single `OnErrorGoto` token for `ON ERROR GOTO 0` (switching error
/// trapping off).
pub fn parse_on_error_goto<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, _, space_b, _, space_c) = (
        Caseless("ON"),
        parse_basic_space1,
        Caseless("ERROR"),
        peek_keyword_end,
        parse_basic_space1,
        cut_err(Caseless("GOTO").context(StrContext::Label("GOTO expected"))),
        parse_basic_space1
    )
        .parse_next(input)?;

    let off: Option<&str> = opt(terminated("0", peek_keyword_end)).parse_next(input)?;
    if off.is_some() {
        return Ok(vec![BasicToken::SimpleToken(
            BasicTokenNoPrefix::OnErrorGoto
        )]);
    }
    let line_num =
        cut_err(parse_line_number_expression.context(StrContext::Label("Line number expected")))
            .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::On),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Error)],
        space_b,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Goto)],
        space_c,
        line_num
    ))
}

/// ON BREAK STOP / CONT / GOSUB line: the ROM's single `OnBreak` token
/// for `ON BREAK`, then the keyword.
pub fn parse_on_break<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, _, _, _, space_a) = (
        Caseless("ON"),
        parse_basic_space1,
        Caseless("BREAK"),
        peek_keyword_end,
        parse_basic_space1
    )
        .parse_next(input)?;

    let what = cut_err(
        alt((
            terminated(Caseless("STOP"), peek_keyword_end)
                .map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Stop)]),
            terminated(Caseless("CONT"), peek_keyword_end)
                .map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Cont)]),
            (
                Caseless("GOSUB"),
                parse_basic_space1,
                cut_err(
                    parse_line_number_expression.context(StrContext::Label("Line number expected"))
                )
            )
                .map(|(_, space, line)| {
                    construct_token_list!(
                        BasicToken::SimpleToken(BasicTokenNoPrefix::Gosub),
                        space,
                        line
                    )
                })
        ))
        .context(StrContext::Label("STOP, CONT or GOSUB expected"))
    )
    .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::OnBreak),
        space_a,
        what
    ))
}

/// SPEED INK period1, period2
pub fn parse_speed_ink<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, space_b, period1, comma, period2) = (
        Caseless("SPEED"),
        parse_basic_space1,
        Caseless("INK"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Period1 expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Period2 expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Speed),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Ink)],
        space_b,
        period1,
        comma,
        period2
    ))
}

/// SPEED WRITE speed
pub fn parse_speed_write<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, space_b, speed) = (
        Caseless("SPEED"),
        parse_basic_space1,
        Caseless("WRITE"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Speed expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Speed),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Write)],
        space_b,
        speed
    ))
}

/// SPEED KEY start_delay, repeat_period
pub fn parse_speed_key<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, space_b, delay, comma, period) = (
        Caseless("SPEED"),
        parse_basic_space1,
        cut_err(Caseless("KEY").context(StrContext::Label("KEY expected"))),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Start delay expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_command_numeric_argument.context(StrContext::Label("Repeat period expected"))
        )
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Speed),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Key)],
        space_b,
        delay,
        comma,
        period
    ))
}

/// RESUME [NEXT / line]
pub fn parse_resume<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_param) = (
        Caseless("RESUME"),
        parse_basic_space0,
        opt(alt((
            Caseless("NEXT").map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Next)]),
            parse_line_number_expression
        )))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Resume),
        space,
        opt_param
    ))
}

simple_keyword_parser!(parse_cont, "CONT", Cont);

/// EVERY <period>[,<timer>] GOSUB <line>
/// Calls the specified subroutine every <period> 50Hz ticks (0.02s)
/// Optional timer number (0-3, default 0)
pub fn parse_every<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("EVERY").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let (space1, period) = (
        parse_basic_space0,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Period expected")))
    )
        .parse_next(input)?;

    // Optional timer number after comma
    let opt_timer = opt((parse_comma, parse_command_numeric_argument)).parse_next(input)?;

    // GOSUB keyword
    let (space2, _, space3, line) = (
        parse_basic_space0,
        cut_err(Caseless("GOSUB").context(StrContext::Label("GOSUB expected"))),
        parse_basic_space1,
        cut_err(parse_line_number_expression.context(StrContext::Label("Line number expected")))
    )
        .parse_next(input)?;

    let res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Every),
        space1,
        period,
        opt_timer,
        space2,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Gosub)],
        space3,
        line
    );

    Ok(res)
}

/// AFTER <time>[,<timer>] GOSUB <line>
/// Calls the specified subroutine after <time> 50Hz ticks (0.02s)
/// Optional timer number (0-3, default 0)
pub fn parse_after<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("AFTER").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let (space1, time) = (
        parse_basic_space0,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Time expected")))
    )
        .parse_next(input)?;

    // Optional timer number after comma
    let opt_timer = opt((parse_comma, parse_command_numeric_argument)).parse_next(input)?;

    // GOSUB keyword
    let (space2, _, space3, line) = (
        parse_basic_space0,
        cut_err(Caseless("GOSUB").context(StrContext::Label("GOSUB expected"))),
        parse_basic_space1,
        cut_err(parse_line_number_expression.context(StrContext::Label("Line number expected")))
    )
        .parse_next(input)?;

    let res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::After),
        space1,
        time,
        opt_timer,
        space2,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Gosub)],
        space3,
        line
    );
    Ok(res)
}

/// LIST [start] [- [end]]
pub fn parse_list<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space) = (Caseless("LIST"), parse_basic_space0).parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::List),
        space
    ))
}

/// DELETE [start] - end
/// DELETE [start] [-end]
pub fn parse_delete<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_range) = (
        Caseless("DELETE"),
        parse_basic_space0,
        opt((
            parse_line_number_expression,
            opt(('-', parse_line_number_expression))
        ))
    )
        .parse_next(input)?;

    Ok(if let Some((start, opt_end)) = opt_range {
        if let Some((_, end)) = opt_end {
            construct_token_list!(
                BasicToken::SimpleToken(BasicTokenNoPrefix::Delete),
                space,
                start,
                vec![BasicToken::SimpleToken(BasicTokenNoPrefix::CharHyphen)],
                end
            )
        }
        else {
            construct_token_list!(
                BasicToken::SimpleToken(BasicTokenNoPrefix::Delete),
                space,
                start
            )
        }
    }
    else {
        construct_token_list!(BasicToken::SimpleToken(BasicTokenNoPrefix::Delete), space)
    })
}

/// RENUM [new_start] [, old_start [, increment]]
pub fn parse_renum<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space) = (Caseless("RENUM"), parse_basic_space0).parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Renum),
        space
    ))
}

/// AUTO [start [, increment]]
pub fn parse_auto<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("AUTO").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space = parse_basic_space0.parse_next(input)?;

    // Optional line number
    let opt_line = opt(parse_line_number_expression).parse_next(input)?;

    // Optional increment after comma
    let opt_increment = if opt_line.is_some() {
        opt((
            parse_comma,
            parse_numeric_expression(NumericExpressionConstraint::Integer)
        ))
        .parse_next(input)?
    }
    else {
        None
    };

    Ok(if let Some(line) = opt_line {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Auto),
            space,
            line,
            opt_increment
        )
    }
    else {
        construct_token_list!(BasicToken::SimpleToken(BasicTokenNoPrefix::Auto), space)
    })
}

/// DEF FN <name>[(<parameters>)]=<expression>
/// Define a user function
pub fn parse_def_fn<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DEF").parse_next(input)?;
    peek(alt((' '.void(), '\t'.void()))).parse_next(input)?;

    let (space1, _, space2) = (
        parse_basic_space1,
        cut_err(Caseless("FN").context(StrContext::Label("FN expected after DEF"))),
        parse_basic_space0
    )
        .parse_next(input)?;

    // Parse function name (must start with valid identifier), and its type mark
    let fn_name = take_while(1.., ('a'..='z', 'A'..='Z', '0'..='9', '.')).parse_next(input)?;
    let fn_sigil = opt(one_of(['%', '$', '!'])).parse_next(input)?;

    // Optional parameter list in parentheses
    let opt_params: OptParenthesizedParams = opt((
        '(',
        parse_basic_space0,
        opt((
            parse_base_variable_name.map(|n| vec![variable_token(n, None)]),
            repeat(
                0..,
                (
                    parse_comma,
                    parse_base_variable_name.map(|n| vec![variable_token(n, None)])
                )
            )
            .map(|v: Vec<(Vec<BasicToken>, Vec<BasicToken>)>| v)
        )),
        parse_basic_space0,
        ')'
    ))
    .parse_next(input)?;

    // Equal sign
    let (space3, _, space4) = (
        parse_basic_space0,
        cut_err('='.context(StrContext::Label("= expected in DEF FN"))),
        parse_basic_space0
    )
        .parse_next(input)?;

    // Expression (can be numeric or string)
    let expression = alt((
        parse_string_expression,
        parse_numeric_expression(NumericExpressionConstraint::None)
    ))
    .parse_next(input)?;

    // The ROM stores the name as a variable (`FNf` is `E4 0D 00 00 E6`), as in `FNf(3)`.
    let fn_name_tokens = vec![variable_token(fn_name.to_owned(), fn_sigil)];

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Def),
        space1,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Fn)],
        space2,
        fn_name_tokens
    );

    if let Some((_, sp1, opt_param_list, sp2, _)) = opt_params {
        res.push(BasicToken::SimpleToken('('.into()));
        AppendToTokenList::append_to(sp1, &mut res);

        if let Some((first_param, rest_params)) = opt_param_list {
            AppendToTokenList::append_to(first_param, &mut res);
            for (comma, param) in rest_params {
                AppendToTokenList::append_to(comma, &mut res);
                AppendToTokenList::append_to(param, &mut res);
            }
        }

        AppendToTokenList::append_to(sp2, &mut res);
        res.push(BasicToken::SimpleToken(')'.into()));
    }

    AppendToTokenList::append_to(space3, &mut res);
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Equal));
    AppendToTokenList::append_to(space4, &mut res);
    AppendToTokenList::append_to(expression, &mut res);

    Ok(res)
}

/// EDIT line
pub fn parse_edit<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, line_num) = (
        Caseless("EDIT"),
        parse_basic_space1,
        cut_err(parse_line_number_expression.context(StrContext::Label("Line number expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Edit),
        space,
        line_num
    ))
}

/// ERASE array [, array, ...]
pub fn parse_erase<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("ERASE").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space = parse_basic_space1.parse_next(input)?;
    let first_var = vec![variable_token(
        parse_base_variable_name.parse_next(input)?,
        None
    )];

    // Parse optional additional array names
    let rest_vars: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_base_variable_name).map(|(mut c, v)| {
            let mut tokens = vec![];
            tokens.append(&mut c);
            tokens.push(variable_token(v, None));
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Erase),
        space,
        first_var
    );
    for other in rest_vars {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

/// SWAP var1, var2
pub fn parse_swap<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, var1, comma, var2) = (
        Caseless("SWAP"),
        parse_basic_space1,
        cut_err(parse_variable.context(StrContext::Label("First variable expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_variable.context(StrContext::Label("Second variable expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Swap),
        space_a,
        var1,
        comma,
        var2
    ))
}

/// DEFINT letter [-letter] [, ...]
pub fn parse_defint<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DEFINT").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space = parse_basic_space1.parse_next(input)?;

    // Parse letter or letter range
    let mut parse_letter_range = |input: &mut &'src str| {
        let first = one_of(('a'..='z', 'A'..='Z')).parse_next(input)?;
        let range = opt(('-', one_of(('a'..='z', 'A'..='Z')))).parse_next(input)?;

        let mut tokens = vec![BasicToken::SimpleToken(first.into())];
        if let Some((_, second)) = range {
            tokens.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharHyphen));
            tokens.push(BasicToken::SimpleToken(second.into()));
        }
        Ok(tokens)
    };

    let first = parse_letter_range.parse_next(input)?;
    let rest: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_letter_range).map(|(mut c, mut r)| {
            let mut tokens = vec![];
            tokens.append(&mut c);
            tokens.append(&mut r);
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Defint),
        space,
        first
    );
    for other in rest {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

/// DEFREAL letter [-letter] [, ...]
pub fn parse_defreal<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DEFREAL").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space = parse_basic_space1.parse_next(input)?;

    // Parse letter or letter range
    let mut parse_letter_range = |input: &mut &'src str| {
        let first = one_of(('a'..='z', 'A'..='Z')).parse_next(input)?;
        let range = opt(('-', one_of(('a'..='z', 'A'..='Z')))).parse_next(input)?;

        let mut tokens = vec![BasicToken::SimpleToken(first.into())];
        if let Some((_, second)) = range {
            tokens.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharHyphen));
            tokens.push(BasicToken::SimpleToken(second.into()));
        }
        Ok(tokens)
    };

    let first = parse_letter_range.parse_next(input)?;
    let rest: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_letter_range).map(|(mut c, mut r)| {
            let mut tokens = vec![];
            tokens.append(&mut c);
            tokens.append(&mut r);
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Defreal),
        space,
        first
    );
    for other in rest {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

/// DEFSTR letter [-letter] [, ...]
pub fn parse_defstr<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("DEFSTR").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space = parse_basic_space1.parse_next(input)?;

    // Parse letter or letter range
    let mut parse_letter_range = |input: &mut &'src str| {
        let first = one_of(('a'..='z', 'A'..='Z')).parse_next(input)?;
        let range = opt(('-', one_of(('a'..='z', 'A'..='Z')))).parse_next(input)?;

        let mut tokens = vec![BasicToken::SimpleToken(first.into())];
        if let Some((_, second)) = range {
            tokens.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharHyphen));
            tokens.push(BasicToken::SimpleToken(second.into()));
        }
        Ok(tokens)
    };

    let first = parse_letter_range.parse_next(input)?;
    let rest: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_letter_range).map(|(mut c, mut r)| {
            let mut tokens = vec![];
            tokens.append(&mut c);
            tokens.append(&mut r);
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Defstr),
        space,
        first
    );
    for other in rest {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

simple_keyword_parser!(parse_tron, "TRON", Tron);
simple_keyword_parser!(parse_troff, "TROFF", Troff);

/// SYMBOL character, row1, row2, ... row8
pub fn parse_symbol<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("SYMBOL").parse_next(input)?;
    peek_keyword_end(input)?;

    let (space_a, char_code) = (
        parse_basic_space0,
        cut_err(
            parse_command_numeric_argument.context(StrContext::Label("Character code expected"))
        )
    )
        .parse_next(input)?;

    // Parse exactly 8 rows of pixel data
    let mut rows: Vec<(Vec<BasicToken>, Vec<BasicToken>)> = Vec::new();
    for _ in 0..8 {
        let (comma, row) = (
            cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
            cut_err(parse_command_numeric_argument.context(StrContext::Label("Row data expected")))
        )
            .parse_next(input)?;
        rows.push((comma, row));
    }

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Symbol),
        space_a,
        char_code
    );
    for (comma, row) in rows {
        AppendToTokenList::append_to(comma, &mut res);
        AppendToTokenList::append_to(row, &mut res);
    }
    Ok(res)
}

/// SYMBOL AFTER expression
pub fn parse_symbol_after<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, mut space_b, mut expr) = (
        Caseless("SYMBOL"),
        parse_basic_space1,
        Caseless("AFTER"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Expression expected")))
    )
        .parse_next(input)?;

    let mut res =
        construct_token_list!(BasicToken::SimpleToken(BasicTokenNoPrefix::Symbol), space_a);
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::After));
    res.append(&mut space_b);
    res.append(&mut expr);

    Ok(res)
}

/// MEMORY address
pub fn parse_memory<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, address) = (
        Caseless("MEMORY"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Address expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Memory),
        space,
        address
    ))
}

/// CURSOR [column] or CURSOR [column,row]
pub fn parse_cursor<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("CURSOR").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space = parse_basic_space0.parse_next(input)?;

    // Try to parse either one or two numeric arguments
    let opt_args = opt(alt((
        // Two arguments: column,row
        (
            parse_command_numeric_argument,
            parse_comma,
            parse_command_numeric_argument
        )
            .map(|(col, comma, row)| (Some(col), Some(comma), Some(row))),
        // One argument: just column
        parse_command_numeric_argument.map(|col| (Some(col), None, None))
    )))
    .parse_next(input)?;

    Ok(if let Some((col, comma, row)) = opt_args {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Cursor),
            space,
            col,
            comma,
            row
        )
    }
    else {
        construct_token_list!(BasicToken::SimpleToken(BasicTokenNoPrefix::Cursor), space)
    })
}

/// TAG [#stream]
pub fn parse_tag<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_canal) =
        (Caseless("TAG"), parse_basic_space0, opt(parse_canal)).parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Tag),
        space,
        opt_canal
    ))
}

/// TAGOFF [#stream]
pub fn parse_tagoff<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, opt_canal) =
        (Caseless("TAGOFF"), parse_basic_space0, opt(parse_canal)).parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Tagoff),
        space,
        opt_canal
    ))
}

/// WAIT port, mask [, inversion]
pub fn parse_wait<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, port, comma1, mask, opt_inv) = (
        Caseless("WAIT"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Port expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Mask expected"))),
        opt((parse_comma, parse_command_numeric_argument))
    )
        .parse_next(input)?;

    let res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Wait),
        space_a,
        port,
        comma1,
        mask,
        opt_inv
    );
    Ok(res)
}

/// WINDOW [#stream,] left, right, top, bottom
pub fn parse_window<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("WINDOW").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        '#'.void(), // Allow WINDOW#channel format
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let (space_a, canal, left, comma1, right, comma2, top, comma3, bottom) = (
        parse_basic_space0,
        opt((parse_canal, parse_comma)),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Left expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Right expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Top expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Bottom expected")))
    )
        .parse_next(input)?;

    Ok(if let Some((canal_tokens, comma)) = canal {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Window),
            space_a,
            canal_tokens,
            comma,
            left,
            comma1,
            right,
            comma2,
            top,
            comma3,
            bottom
        )
    }
    else {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Window),
            space_a,
            left,
            comma1,
            right,
            comma2,
            top,
            comma3,
            bottom
        )
    })
}

/// WINDOW SWAP stream1, stream2
pub fn parse_window_swap<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, space_b, stream1, comma, stream2) = (
        Caseless("WINDOW"),
        parse_basic_space1,
        Caseless("SWAP"),
        parse_basic_space1,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Stream1 expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Stream2 expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Window),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Swap)],
        space_b,
        stream1,
        comma,
        stream2
    ))
}

/// GRAPHICS PEN [mode]
pub fn parse_graphics_pen<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, space_b, opt_mode, opt_background) = (
        Caseless("GRAPHICS"),
        parse_basic_space1,
        Caseless("PEN"),
        parse_basic_space0,
        opt(parse_numeric_expression(NumericExpressionConstraint::None)),
        opt((parse_comma, parse_command_numeric_argument))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Graphics),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Pen)],
        space_b,
        opt_mode,
        opt_background
    ))
}

/// GRAPHICS PAPER [mode]
pub fn parse_graphics_paper<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, space_b, opt_mode) = (
        Caseless("GRAPHICS"),
        parse_basic_space1,
        cut_err(Caseless("PAPER").context(StrContext::Label("PAPER expected"))),
        parse_basic_space0,
        opt(parse_numeric_expression(NumericExpressionConstraint::None))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Graphics),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Paper)],
        space_b,
        opt_mode
    ))
}

/// ORIGIN x, y [, left, right, top, bottom]
pub fn parse_origin<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("ORIGIN").parse_next(input)?;
    peek_keyword_end(input)?;

    let (space_a, x, comma1, y, opt_bounds) = (
        parse_basic_space0,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("X coordinate expected"))
        ),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Y coordinate expected"))
        ),
        opt((
            parse_comma,
            parse_numeric_expression(NumericExpressionConstraint::None),
            parse_comma,
            parse_numeric_expression(NumericExpressionConstraint::None),
            parse_comma,
            parse_numeric_expression(NumericExpressionConstraint::None),
            parse_comma,
            parse_numeric_expression(NumericExpressionConstraint::None)
        ))
    )
        .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Origin),
        space_a,
        x,
        comma1,
        y
    );
    if let Some((mut c2, mut left, mut c3, mut right, mut c4, mut top, mut c5, mut bottom)) =
        opt_bounds
    {
        res.append(&mut c2);
        res.append(&mut left);
        res.append(&mut c3);
        res.append(&mut right);
        res.append(&mut c4);
        res.append(&mut top);
        res.append(&mut c5);
        res.append(&mut bottom);
    }
    Ok(res)
}

/// CLG [ink]
pub fn parse_clg<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("CLG").parse_next(input)?;
    peek_keyword_end(input)?;

    let (space, opt_ink) = (
        parse_basic_space0,
        opt(parse_numeric_expression(
            NumericExpressionConstraint::Integer
        ))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Clg),
        space,
        opt_ink
    ))
}

/// MASK [ink1] [, ink2]
pub fn parse_mask<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("MASK").parse_next(input)?;
    peek_keyword_end(input)?;

    let (space, opt_ink1, opt_ink2) = (
        parse_basic_space0,
        opt(parse_command_numeric_argument),
        opt((parse_comma, parse_command_numeric_argument))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Mask),
        space,
        opt_ink1,
        opt_ink2
    ))
}

simple_keyword_parser!(parse_frame, "FRAME", Frame);

/// CHAIN filename [, line]
pub fn parse_chain<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, filename, opt_line) = (
        Caseless("CHAIN"),
        parse_basic_space0,
        cut_err(parse_quoted_string(true).context(StrContext::Label("Filename expected"))),
        opt((parse_comma, parse_command_numeric_argument))
    )
        .parse_next(input)?;

    let res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Chain),
        space_a,
        filename,
        opt_line
    );
    Ok(res)
}

/// MERGE filename
pub fn parse_merge<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, filename) = (
        Caseless("MERGE"),
        parse_basic_space0,
        cut_err(parse_quoted_string(true).context(StrContext::Label("Filename expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Merge),
        space_a,
        filename
    ))
}

simple_keyword_parser!(parse_cat, "CAT", Cat);

/// OPENIN filename
pub fn parse_openin<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, filename) = (
        Caseless("OPENIN"),
        parse_basic_space0,
        cut_err(parse_quoted_string(true).context(StrContext::Label("Filename expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Openin),
        space_a,
        filename
    ))
}

/// OPENOUT filename
pub fn parse_openout<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, filename) = (
        Caseless("OPENOUT"),
        parse_basic_space0,
        cut_err(parse_quoted_string(true).context(StrContext::Label("Filename expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Openout),
        space_a,
        filename
    ))
}

simple_keyword_parser!(parse_closein, "CLOSEIN", Closein);
simple_keyword_parser!(parse_closeout, "CLOSEOUT", Closeout);

/// LINE INPUT [#stream,] [;] ["prompt";] variable
pub fn parse_line_input<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("LINE").parse_next(input)?;
    peek(alt((' '.void(), '\t'.void()))).parse_next(input)?;

    let space_a = parse_basic_space1.parse_next(input)?;
    let _ = cut_err(Caseless("INPUT").context(StrContext::Label("INPUT expected")))
        .parse_next(input)?;
    let space_b = parse_basic_space0.parse_next(input)?;
    let canal = opt(parse_canal).parse_next(input)?;
    let space_c = parse_basic_space0.parse_next(input)?;
    let sep = opt(one_of([';', ','])).parse_next(input)?;
    let space_d = parse_basic_space0.parse_next(input)?;
    let string = opt(parse_quoted_string(true)).parse_next(input)?;
    let space_e = parse_basic_space0.parse_next(input)?;
    let comma = opt(one_of([';', ','])).parse_next(input)?;
    let space_f = parse_basic_space0.parse_next(input)?;
    let var = parse_variable.parse_next(input)?;

    let sep_token = sep.map(|s| vec![BasicToken::SimpleToken(s.into())]);
    let comma_token = comma.map(|c| vec![BasicToken::SimpleToken(c.into())]);

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Line),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Input)],
        space_b,
        canal,
        space_c,
        sep_token,
        space_d,
        string,
        space_e,
        comma_token,
        space_f,
        var
    ))
}

/// ENT tone_envelope, section1_steps [, section2_steps, ...]
pub fn parse_ent<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("ENT").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space_a = parse_basic_space0.parse_next(input)?;
    let envelope = parse_command_numeric_argument.parse_next(input)?;

    // Parse optional additional comma-separated parameters
    let additional: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_command_numeric_argument).map(|(mut comma, mut val)| {
            let mut tokens = vec![];
            tokens.append(&mut comma);
            tokens.append(&mut val);
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Ent),
        space_a,
        envelope
    );
    for other in additional {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

/// ENV volume_envelope, section1_steps [, section2_steps, ...]
pub fn parse_env<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("ENV").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let space_a = parse_basic_space0.parse_next(input)?;
    let envelope = parse_command_numeric_argument.parse_next(input)?;

    // Parse optional additional comma-separated parameters
    let additional: Vec<Vec<BasicToken>> = repeat(
        0..,
        (parse_comma, parse_command_numeric_argument).map(|(mut comma, mut val)| {
            let mut tokens = vec![];
            tokens.append(&mut comma);
            tokens.append(&mut val);
            tokens
        })
    )
    .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Env),
        space_a,
        envelope
    );
    for other in additional {
        AppendToTokenList::append_to(other, &mut res);
    }
    Ok(res)
}

/// RELEASE channel
pub fn parse_release<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("RELEASE").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let (space, channel) = (
        parse_basic_space0,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Channel expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Release),
        space,
        channel
    ))
}

/// KEY key_number, string
pub fn parse_key<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, key_num, comma, text) = (
        Caseless("KEY"),
        parse_basic_space0,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Key number expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_string_expression.context(StrContext::Label("String expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Key),
        space_a,
        key_num,
        comma,
        text
    ))
}

/// KEY DEF key_number, repeat [, normal [, shifted [, control]]]
pub fn parse_key_def<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space_a, _, space_b, key_num, comma1, repeat_key, mut characters) = (
        Caseless("KEY"),
        parse_basic_space0,
        Caseless("DEF"),
        parse_basic_space0,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Key number expected"))),
        cut_err(parse_comma.context(StrContext::Label("Comma expected"))),
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Repeat expected"))),
        repeat::<_, _, Vec<_>, _, _>(0..=3, (parse_comma, parse_command_numeric_argument))
    )
        .parse_next(input)?;

    let mut res = construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Key),
        space_a,
        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Def)],
        space_b,
        key_num,
        comma1,
        repeat_key
    );
    for character in characters.drain(..) {
        AppendToTokenList::append_to(Some(character), &mut res);
    }
    Ok(res)
}

/// ZONE width
pub fn parse_zone<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, width) = (
        Caseless("ZONE"),
        parse_basic_space0,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Width expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Zone),
        space,
        width
    ))
}

/// WIDTH width
pub fn parse_width<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, space, width) = (
        Caseless("WIDTH"),
        parse_basic_space0,
        cut_err(parse_command_numeric_argument.context(StrContext::Label("Width expected")))
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::Width),
        space,
        width
    ))
}

/// WRITE [#stream,] expression [, expression, ...]
pub fn parse_write<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("WRITE").parse_next(input)?;
    peek(alt((
        ' '.void(),
        '\t'.void(),
        '#'.void(),
        ':'.void(),
        '\n'.void(),
        '\r'.void(),
        eof.void()
    )))
    .parse_next(input)?;

    let (space, opt_canal_comma) =
        (parse_basic_space0, opt((parse_canal, parse_comma))).parse_next(input)?;

    // Parse data values (comma-separated print expressions)
    let opt_values: Option<(Vec<BasicToken>, Vec<Vec<BasicToken>>)> = opt((
        parse_print_expression,
        repeat(
            0..,
            (parse_comma, parse_print_expression).map(|(mut c, mut expr)| {
                let mut tokens = vec![];
                tokens.append(&mut c);
                tokens.append(&mut expr);
                tokens
            })
        )
    ))
    .parse_next(input)?;

    let mut res = if let Some((canal, comma)) = opt_canal_comma {
        construct_token_list!(
            BasicToken::SimpleToken(BasicTokenNoPrefix::Write),
            space,
            canal,
            comma
        )
    }
    else {
        construct_token_list!(BasicToken::SimpleToken(BasicTokenNoPrefix::Write), space)
    };
    if let Some((first, rest)) = opt_values {
        AppendToTokenList::append_to(first, &mut res);
        for other in rest {
            AppendToTokenList::append_to(other, &mut res);
        }
    }
    Ok(res)
}

simple_keyword_parser!(parse_ei, "EI", Ei);
simple_keyword_parser!(parse_di, "DI", Di);

/// MID$(variable, start_pos[, length]) = expression
/// String assignment that modifies part of a string in place
pub fn parse_mid_assign<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let _ = Caseless("MID$").parse_next(input)?;
    peek(alt((' '.void(), '\t'.void(), '('.void()))).parse_next(input)?;

    let (space1, open) = (
        parse_basic_space0,
        cut_err('('.context(StrContext::Label("( expected after MID$")))
    )
        .parse_next(input)?;

    // String variable
    let var = cut_err(parse_string_variable.context(StrContext::Label("String variable expected")))
        .parse_next(input)?;

    // Comma
    let comma1 = cut_err(parse_comma.context(StrContext::Label(", expected"))).parse_next(input)?;

    // Start position
    let start_pos = cut_err(
        parse_command_numeric_argument.context(StrContext::Label("Start position expected"))
    )
    .parse_next(input)?;

    // Optional length after comma
    let opt_length = opt((parse_comma, parse_command_numeric_argument)).parse_next(input)?;

    let (space2, close, space3, equals, space4) = (
        parse_basic_space0,
        cut_err(')'.context(StrContext::Label(") expected"))),
        parse_basic_space0,
        cut_err('='.context(StrContext::Label("= expected in MID$ assignment"))),
        parse_basic_space0
    )
        .parse_next(input)?;

    // Value to assign (string expression)
    let value =
        cut_err(parse_string_expression.context(StrContext::Label("String expression expected")))
            .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::MidDollar),
        space1,
        vec![BasicToken::SimpleToken(open.into())],
        var,
        comma1,
        start_pos,
        opt_length,
        space2,
        vec![BasicToken::SimpleToken(close.into())],
        space3,
        vec![BasicToken::SimpleToken(equals.into())],
        space4,
        value
    ))
}

/// Parse the instructions that do not need a prefix byte
/// TODO Add all the other instructions"],
/// Parse a basic value
/// Parse large integers (>65535) as floating-point values
/// This handles BASIC's automatic promotion of large integer literals to float
pub fn parse_large_integer_as_float<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    let int_str = (opt('-'), take_while(1.., '0'..='9'))
        .take()
        .verify(|s: &str| {
            // Only match if it's a valid integer that's too large for 16-bit
            // (more than 5 digits, or 5 digits but > 65535)
            if let Some(stripped) = s.strip_prefix('-') {
                if stripped.len() > 5 {
                    return true;
                }
                if let Ok(val) = stripped.parse::<u32>() {
                    return val > 32768;
                }
            }
            else {
                if s.len() > 5 {
                    return true;
                }
                if let Ok(val) = s.parse::<u32>() {
                    return val > 65535;
                }
            }
            false
        })
        .parse_next(input)?;

    // Convert to float
    match BasicFloat::try_from(int_str) {
        Ok(basic_float) => {
            Ok(BasicToken::Constant(
                BasicTokenNoPrefix::ValueFloatingPoint,
                BasicValue::Float(basic_float)
            ))
        },
        Err(_) => Err(ErrMode::Cut(ContextError::new()))
    }
}

pub fn parse_basic_value<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    alt((
        parse_floating_point,
        parse_integer_value_16bits,
        parse_large_integer_as_float
    ))
    .parse_next(input)
}

/// Like `parse_basic_value`, but a plain decimal literal uses the compact
/// forms - see `parse_decimal_value_16bits_compact`.
pub fn parse_basic_value_compact<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    alt((
        parse_floating_point,
        parse_binary_value_16bits,
        parse_hexadecimal_value_16bits,
        parse_decimal_value_16bits_compact,
        parse_large_integer_as_float
    ))
    .parse_next(input)
}

/// Parse a general expression that could be numeric or string
/// This is used for IF and WHILE conditions
/// Handles: boolean_term [AND/OR/XOR boolean_term]*
/// where boolean_term is: numeric_expr [comp_op numeric_expr] | string_expr comp_op string_expr
pub fn parse_general_expression<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    // Parse first boolean term
    let mut res = parse_boolean_term(input)?;

    // Parse optional AND/OR/XOR operators with more boolean terms
    loop {
        let checkpoint = input.checkpoint();

        // Try to parse space + logical operator + space
        let logical_result = (
            parse_basic_space1,
            alt((
                Caseless("AND").map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::And)),
                Caseless("OR").map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::Or)),
                Caseless("XOR").map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::Xor))
            )),
            parse_basic_space0
        )
            .parse_next(input);

        if let Ok((mut space1, logical_op, mut space2)) = logical_result {
            // Try to parse the RHS boolean term
            if let Ok(mut rhs) = parse_boolean_term(input) {
                res.append(&mut space1);
                res.push(logical_op);
                res.append(&mut space2);
                res.append(&mut rhs);
            }
            else {
                // Failed to parse RHS, restore and stop
                input.reset(&checkpoint);
                break;
            }
        }
        else {
            // No logical operator, restore and stop
            input.reset(&checkpoint);
            break;
        }
    }

    Ok(res)
}

/// Parse a single boolean term (comparison expression)
/// Can be: string_comp | numeric_expr [comp_op numeric_expr]
fn parse_boolean_term<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    alt((
        // Try string comparison first: string_expr comp_op string_expr
        |input: &mut &'src str| -> BasicSeveralTokensResult<'src> {
            let mut res = parse_string_expression(input)?;

            // Must have a comparison operator
            let (mut space1, op, mut space2) = (
                parse_basic_space0,
                alt((
                    "<=".map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::LessThanOrEqual)),
                    ">=".map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::GreaterOrEqual)),
                    "<>".map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::NotEqual)),
                    "<".map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::LessThan)),
                    ">".map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::GreaterThan)),
                    "=".map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::Equal))
                )),
                parse_basic_space0
            )
                .parse_next(input)?;

            res.append(&mut space1);
            res.push(op);
            res.append(&mut space2);

            // Parse RHS string expression
            let mut rhs = parse_string_expression(input)?;
            res.append(&mut rhs);

            Ok(res)
        },
        // Otherwise parse as numeric term (which may or may not have comparison)
        // This handles: x<300, (x+y)>10, just x, etc.
        // But NOT: x<300 AND y>10 (that's handled by parse_general_expression)
        parse_numeric_term
    ))
    .parse_next(input)
}

/// Parse a parenthesized numeric expression: (expression)
fn parse_parenthesized_numeric_expression<'src>(
    input: &mut &'src str
) -> BasicSeveralTokensResult<'src> {
    let (_, expr, _) = (
        '(',
        parse_numeric_expression(NumericExpressionConstraint::None),
        ')'
    )
        .parse_next(input)?;

    Ok(construct_token_list!(
        BasicToken::SimpleToken(BasicTokenNoPrefix::CharOpenParenthesis),
        expr,
        vec![BasicToken::SimpleToken(
            BasicTokenNoPrefix::CharCloseParenthesis
        )]
    ))
}

/// Parse a numeric term for boolean expressions
/// This is like parse_numeric_expression but stops at AND/OR/XOR
fn parse_numeric_term<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    // Handle optional unary +/- at the start
    let mut res = parse_unary_operators(input)?;

    // Parse the first value (number, variable, function call, or parenthesized expression)
    let mut value_tokens = alt((
        alt((
            parse_asc,
            parse_val,
            parse_len,
            parse_min,
            parse_max,
            parse_round,
            parse_all_generated_numeric_functions_any,
            parse_all_generated_numeric_functions_any2,
            parse_all_generated_numeric_functions_int
        )),
        alt((
            parse_parenthesized_numeric_expression,
            parse_basic_value.map(|v| vec![v]),
            parse_integer_variable,
            parse_float_variable
        ))
    ))
    .parse_next(input)?;
    res.append(&mut value_tokens);

    // Parse operators and continuation but STOP at AND/OR/XOR
    loop {
        let checkpoint = input.checkpoint();

        // Try to parse optional leading space
        let space_result = parse_basic_space0.parse_next(input);

        // Check if next token is AND/OR/XOR - if so, stop
        let is_logical: ModalResult<_, ContextError<StrContext>> =
            peek(alt((Caseless("AND"), Caseless("OR"), Caseless("XOR")))).parse_next(input);

        if is_logical.is_ok() {
            input.reset(&checkpoint);
            break;
        }

        // Try to parse an operator
        let op_result: ModalResult<Vec<BasicToken>, ContextError<StrContext>> = alt((
            alt((
                Caseless("MOD").map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Mod)]),
                "<=".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::LessThanOrEqual)]),
                ">=".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::GreaterOrEqual)]),
                "<>".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::NotEqual)]),
                "<".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::LessThan)]),
                ">".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::GreaterThan)]),
                "=".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Equal)]),
                "^".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Power)]),
                "\\".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::IntegerDivision)])
            )),
            alt((
                "*".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Multiplication)]),
                "/".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Division)]),
                "+".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Addition)]),
                "-".map(|_| {
                    vec![BasicToken::SimpleToken(
                        BasicTokenNoPrefix::SubstractionOrUnaryMinus
                    )]
                })
            ))
        ))
        .parse_next(input);

        if let Ok(mut operator) = op_result {
            // Successfully parsed operator, now parse RHS
            if let Ok(mut space) = space_result {
                res.append(&mut space);
            }
            res.append(&mut operator);

            // Parse optional space after operator
            let mut space_after = parse_basic_space0.parse_next(input).unwrap_or_default();
            res.append(&mut space_after);
            res.append(&mut parse_unary_operators(input)?);

            // Parse next value
            if let Ok(mut next_value) = alt((
                alt((
                    parse_asc,
                    parse_val,
                    parse_len,
                    parse_min,
                    parse_max,
                    parse_round,
                    parse_all_generated_numeric_functions_any,
                    parse_all_generated_numeric_functions_any2,
                    parse_all_generated_numeric_functions_int
                )),
                alt((
                    parse_parenthesized_numeric_expression,
                    parse_basic_value.map(|v| vec![v]),
                    parse_integer_variable,
                    parse_float_variable
                ))
            ))
            .parse_next(input)
            {
                res.append(&mut next_value);
            }
            else {
                // Failed to parse value after operator, restore
                input.reset(&checkpoint);
                break;
            }
        }
        else {
            // No operator found, restore and stop
            input.reset(&checkpoint);
            break;
        }
    }

    Ok(res)
}

pub fn parse_string_expression<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    // Parse first string value
    let mut result = alt((
        alt((
            parse_quoted_string(false),
            parse_chr_dollar,
            parse_mid_dollar,
            parse_left_dollar,
            parse_right_dollar,
            parse_lower_dollar,
            parse_upper_dollar,
            parse_space_dollar,
            parse_str_dollar
        )),
        alt((
            parse_string_dollar,
            parse_bin_dollar,
            parse_dec_dollar,
            parse_hex_dollar,
            parse_inkey_dollar,
            parse_copychar_dollar,
            parse_string_variable
        ))
    ))
    .parse_next(input)?;

    // Parse additional concatenations: +string_value
    let concatenations: Vec<Vec<BasicToken>> = repeat(
        0..,
        (
            parse_basic_space0,
            '+',
            parse_basic_space0,
            alt((
                alt((
                    parse_quoted_string(false),
                    parse_chr_dollar,
                    parse_mid_dollar,
                    parse_left_dollar,
                    parse_right_dollar,
                    parse_lower_dollar,
                    parse_upper_dollar,
                    parse_space_dollar,
                    parse_str_dollar
                )),
                alt((
                    parse_string_dollar,
                    parse_bin_dollar,
                    parse_dec_dollar,
                    parse_hex_dollar,
                    parse_inkey_dollar,
                    parse_copychar_dollar,
                    parse_string_variable
                ))
            ))
        )
            .map(|(mut space_before, plus, mut space_after, mut value)| {
                let mut tokens = Vec::new();
                tokens.append(&mut space_before);
                let _ = plus;
                // the operator token (&F4), not the character
                tokens.push(BasicToken::SimpleToken(BasicTokenNoPrefix::Addition));
                tokens.append(&mut space_after);
                tokens.append(&mut value);
                tokens
            })
    )
    .parse_next(input)?;

    for mut concat in concatenations {
        result.append(&mut concat);
    }

    Ok(result)
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum NumericExpressionConstraint {
    None,
    Integer,
    /// Like `None`, but small non-negative literals directly in this
    /// expression use the compact `ConstantNumber0`..`10`/
    /// `ValueIntegerDecimal8bits` encodings - confirmed correct only for a
    /// `LET`/assignment's own right-hand side (`parse_assign` is the only
    /// caller). A command argument (`MODE 1`, `PEN 0`) or a function
    /// argument (`CHR$(231)`) always uses the generic 16-bit form even for
    /// a small value - confirmed wrong to compact, against a real CPC's
    /// own re-save of pendulum.bas. Nested parenthesised sub-expressions
    /// and function arguments do not inherit this constraint (see
    /// `parse_parenthesized_numeric_expression`/`parse_chr_dollar`, which
    /// hardcode `None` for their own contents), which is exactly why this
    /// mirrors `None` rather than threading a flag through every
    /// expression-grammar function.
    AssignmentValue
}

/// Parse an optional unary +/- operator
/// The signs and the `NOT`s before a value, with the spaces that follow them.
fn parse_unary_operators<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let mut res = Vec::new();
    loop {
        let operator = opt(alt((
            (
                Caseless("NOT"),
                peek(alt((
                    one_of([' ', '\t', '(', '-', '+', '&']),
                    one_of('0'..='9')
                )))
            )
                .value(BasicToken::SimpleToken(BasicTokenNoPrefix::Not)),
            '-'.value(BasicToken::SimpleToken(
                BasicTokenNoPrefix::SubstractionOrUnaryMinus
            )),
            '+'.value(BasicToken::SimpleToken(BasicTokenNoPrefix::Addition))
        )))
        .parse_next(input)?;
        let Some(operator) = operator
        else {
            return Ok(res);
        };
        res.push(operator);
        res.append(&mut parse_basic_space0.parse_next(input)?);
    }
}

/// TODO check that some generated functions do not generate strings even if they consume numbers
pub fn parse_numeric_expression<'code>(
    constraint: NumericExpressionConstraint
) -> impl Fn(&mut &'code str) -> BasicSeveralTokensResult<'code> {
    // XXX Functions must be parsed first
    move |input: &mut &'code str| {
        // Handle optional unary +/- at the start
        let mut res = parse_unary_operators(input)?;

        let mut value_tokens = match constraint {
            NumericExpressionConstraint::None => {
                alt((
                    alt((
                        parse_asc,
                        parse_val,
                        parse_len,
                        parse_min,
                        parse_max,
                        parse_round,
                        parse_all_generated_numeric_functions_any,
                        parse_all_generated_numeric_functions_any2,
                        parse_all_generated_numeric_functions_int
                    )),
                    alt((
                        parse_parenthesized_numeric_expression,
                        parse_niladic_functions,
                        parse_basic_value.map(|v| vec![v]),
                        parse_integer_variable,
                        parse_float_variable
                    ))
                ))
                .parse_next(input)?
            },
            NumericExpressionConstraint::Integer => {
                alt((
                    parse_asc,
                    parse_val,
                    parse_len,
                    parse_all_generated_numeric_functions_int,
                    parse_niladic_functions,
                    parse_integer_value_16bits.map(|v| vec![v]),
                    parse_integer_variable
                ))
                .parse_next(input)?
            },
            NumericExpressionConstraint::AssignmentValue => {
                alt((
                    alt((
                        parse_asc,
                        parse_val,
                        parse_len,
                        parse_min,
                        parse_max,
                        parse_round,
                        parse_all_generated_numeric_functions_any,
                        parse_all_generated_numeric_functions_any2,
                        parse_all_generated_numeric_functions_int
                    )),
                    alt((
                        parse_parenthesized_numeric_expression,
                        parse_niladic_functions,
                        parse_basic_value_compact.map(|v| vec![v]),
                        parse_integer_variable,
                        parse_float_variable
                    ))
                ))
                .parse_next(input)?
            },
        };
        res.append(&mut value_tokens);

        // Parse operators and continuation of expression
        // We need to be careful not to consume input greedily
        loop {
            // Save current position to restore if operator parsing fails
            let checkpoint = input.checkpoint();

            // Try to parse optional leading space
            let space_result = parse_basic_space0.parse_next(input);

            // Try to parse an operator
            let op_result: ModalResult<Vec<BasicToken>, ContextError<StrContext>> = alt((
                alt((
                    Caseless("MOD").map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Mod)]),
                    Caseless("AND").map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::And)]),
                    Caseless("OR").map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Or)]),
                    Caseless("XOR").map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Xor)]),
                    "<=".map(|_| {
                        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::LessThanOrEqual)]
                    }),
                    ">=".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::GreaterOrEqual)]),
                    "<>".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::NotEqual)]),
                    "<".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::LessThan)]),
                    ">".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::GreaterThan)])
                )),
                alt((
                    "=".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Equal)]),
                    "^".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Power)]),
                    "\\".map(|_| {
                        vec![BasicToken::SimpleToken(BasicTokenNoPrefix::IntegerDivision)]
                    }),
                    "*".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Multiplication)]),
                    "/".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Division)]),
                    "+".map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Addition)]),
                    "-".map(|_| {
                        vec![BasicToken::SimpleToken(
                            BasicTokenNoPrefix::SubstractionOrUnaryMinus
                        )]
                    })
                ))
            ))
            .parse_next(input);

            // If operator parsing failed, restore position and exit loop
            if op_result.is_err() {
                input.reset(&checkpoint);
                break;
            }

            // Operator found, commit the space and operator tokens
            let mut space = space_result.unwrap();
            let mut op_tokens = op_result.unwrap();
            res.append(&mut space);
            res.append(&mut op_tokens);

            // Parse optional trailing space
            let mut space2 = parse_basic_space0.parse_next(input)?;
            res.append(&mut space2);
            res.append(&mut parse_unary_operators(input)?);

            // Parse the right-hand side
            let mut rhs = match constraint {
                NumericExpressionConstraint::None => {
                    alt((
                        alt((
                            parse_asc,
                            parse_val,
                            parse_len,
                            parse_min,
                            parse_max,
                            parse_round
                        )),
                        alt((
                            parse_all_generated_numeric_functions_any,
                            parse_all_generated_numeric_functions_any2,
                            parse_all_generated_numeric_functions_int,
                            parse_parenthesized_numeric_expression,
                            parse_niladic_functions,
                            parse_basic_value.map(|v| vec![v]),
                            parse_integer_variable,
                            parse_float_variable
                        ))
                    ))
                    .parse_next(input)?
                },
                NumericExpressionConstraint::Integer => {
                    alt((
                        parse_asc,
                        parse_val,
                        parse_len,
                        parse_all_generated_numeric_functions_int,
                        parse_niladic_functions,
                        parse_integer_value_16bits.map(|v| vec![v]),
                        parse_integer_variable
                    ))
                    .parse_next(input)?
                },
                NumericExpressionConstraint::AssignmentValue => {
                    alt((
                        alt((
                            parse_asc,
                            parse_val,
                            parse_len,
                            parse_min,
                            parse_max,
                            parse_round
                        )),
                        alt((
                            parse_all_generated_numeric_functions_any,
                            parse_all_generated_numeric_functions_any2,
                            parse_all_generated_numeric_functions_int,
                            parse_parenthesized_numeric_expression,
                            parse_niladic_functions,
                            parse_basic_value_compact.map(|v| vec![v]),
                            parse_integer_variable,
                            parse_float_variable
                        ))
                    ))
                    .parse_next(input)?
                },
            };
            res.append(&mut rhs);
        }

        Ok(res)
    }
}

fn parse_any_string_function<'code>(
    name: &'static str,
    code: BasicToken
) -> impl Fn(&mut &'code str) -> BasicSeveralTokensResult<'code> {
    move |input: &mut &'code str| -> BasicSeveralTokensResult<'code> {
        let (code, mut space_a, open, mut expr, close) = (
            Caseless(name).map(|_| code.clone()),
            parse_basic_space0,
            '(',
            cut_err(parse_string_expression.context(StrContext::Label("Wrong parameter"))),
            cut_err(')'.context(StrContext::Label("Missing ')'")))
        )
            .parse_next(input)?;

        let mut res = Vec::new();
        res.push(code);
        res.append(&mut space_a);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(open)));
        res.append(&mut expr);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(close)));

        Ok(res)
    }
}

macro_rules! generate_string_functions {
    (
            $($name:ident: $code:expr_2021),+

    )=> {
            $(paste! {
                pub fn [<parse_ $name:lower>]<'src>(input:&mut  &'src str) -> BasicSeveralTokensResult<'src>{
                        parse_any_string_function(
                            stringify!($name),
                            $code,
                        ).parse_next(input)
                }
            })+

            // Removed macro-generated parse_all_generated_string_functions; use manual version below

};
}

generate_string_functions! {
    ASC: BasicToken::PrefixedToken(BasicTokenPrefixed::Asc),
    LEN: BasicToken::PrefixedToken(BasicTokenPrefixed::Len),
    VAL: BasicToken::PrefixedToken(BasicTokenPrefixed::Val)
}

// Manual expansion for winnow v1 compatibility (no tuple > 10)
#[allow(clippy::needless_lifetimes)]
pub fn parse_all_generated_string_functions<'src>(
    input: &mut &'src str
) -> BasicSeveralTokensResult<'src> {
    // Only 3, so no need to chunk
    alt((parse_asc, parse_len, parse_val)).parse_next(input)
}

/// CHR$(code)
/// Returns a string containing the character with the given ASCII code
/// Note: works with float on the amstrad cpc
fn parse_chr_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_numeric_function(
        "CHR$",
        BasicToken::PrefixedToken(BasicTokenPrefixed::ChrDollar),
        NumericExpressionConstraint::None
    )
    .parse_next(input)
}

/// MID$(string, start, [length])
fn parse_mid_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (
        code,
        mut space_a,
        _open,
        mut string_expr,
        mut space_b,
        _comma1,
        mut space_c,
        mut start_expr,
        opt_length
    ) = (
        Caseless("MID$").map(|_| BasicToken::SimpleToken(BasicTokenNoPrefix::MidDollar)),
        parse_basic_space0,
        '(',
        cut_err(parse_string_expression.context(StrContext::Label("string expression"))),
        parse_basic_space0,
        cut_err(','.context(StrContext::Label(","))),
        parse_basic_space0,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("start position"))
        ),
        opt((
            parse_basic_space0,
            ',',
            parse_basic_space0,
            parse_numeric_expression(NumericExpressionConstraint::None)
        ))
    )
        .parse_next(input)?;

    let _close = cut_err(')'.context(StrContext::Label(")"))).parse_next(input)?;

    let mut res = vec![code];
    res.append(&mut space_a);
    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharOpenParenthesis
    ));
    res.append(&mut string_expr);
    res.append(&mut space_b);
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharComma));
    res.append(&mut space_c);
    res.append(&mut start_expr);

    if let Some((mut space_d, _comma, mut space_e, mut length_expr)) = opt_length {
        res.append(&mut space_d);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharComma));
        res.append(&mut space_e);
        res.append(&mut length_expr);
    }

    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharCloseParenthesis
    ));
    Ok(res)
}

/// LEFT$(string, length)
fn parse_left_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (
        code,
        mut space_a,
        _open,
        mut string_expr,
        mut space_b,
        _comma,
        mut space_c,
        mut length_expr,
        _close
    ) = (
        Caseless("LEFT$").map(|_| BasicToken::PrefixedToken(BasicTokenPrefixed::LeftDollar)),
        parse_basic_space0,
        '(',
        cut_err(parse_string_expression.context(StrContext::Label("string expression"))),
        parse_basic_space0,
        cut_err(','.context(StrContext::Label(","))),
        parse_basic_space0,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("length"))
        ),
        cut_err(')'.context(StrContext::Label(")")))
    )
        .parse_next(input)?;

    let mut res = vec![code];
    res.append(&mut space_a);
    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharOpenParenthesis
    ));
    res.append(&mut string_expr);
    res.append(&mut space_b);
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharComma));
    res.append(&mut space_c);
    res.append(&mut length_expr);
    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharCloseParenthesis
    ));
    Ok(res)
}

/// RIGHT$(string, length)
fn parse_right_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (
        code,
        mut space_a,
        _open,
        mut string_expr,
        mut space_b,
        _comma,
        mut space_c,
        mut length_expr,
        _close
    ) = (
        Caseless("RIGHT$").map(|_| BasicToken::PrefixedToken(BasicTokenPrefixed::RightDollar)),
        parse_basic_space0,
        '(',
        cut_err(parse_string_expression.context(StrContext::Label("string expression"))),
        parse_basic_space0,
        cut_err(','.context(StrContext::Label(","))),
        parse_basic_space0,
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("length"))
        ),
        cut_err(')'.context(StrContext::Label(")")))
    )
        .parse_next(input)?;

    let mut res = vec![code];
    res.append(&mut space_a);
    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharOpenParenthesis
    ));
    res.append(&mut string_expr);
    res.append(&mut space_b);
    res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharComma));
    res.append(&mut space_c);
    res.append(&mut length_expr);
    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharCloseParenthesis
    ));
    Ok(res)
}

/// SPACE$(count)
/// Returns a string of 'count' spaces
fn parse_space_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_numeric_function(
        "SPACE$",
        BasicToken::PrefixedToken(BasicTokenPrefixed::SpaceDollar),
        NumericExpressionConstraint::None
    )
    .parse_next(input)
}

/// STR$(number)
/// Converts a number to its string representation
fn parse_str_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_numeric_function(
        "STR$",
        BasicToken::PrefixedToken(BasicTokenPrefixed::StrDollar),
        NumericExpressionConstraint::None
    )
    .parse_next(input)
}

/// LOWER$(string)
/// Converts a string to lowercase
fn parse_lower_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_string_function(
        "LOWER$",
        BasicToken::PrefixedToken(BasicTokenPrefixed::LowerDollar)
    )
    .parse_next(input)
}

/// UPPER$(string)
/// Converts a string to uppercase
fn parse_upper_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_string_function(
        "UPPER$",
        BasicToken::PrefixedToken(BasicTokenPrefixed::UpperDollar)
    )
    .parse_next(input)
}

/// INSTR([start,] haystack$, needle$) - the position of needle$ within
/// haystack$, optionally starting the search at `start`. Had no parser at
/// all, confirmed against gofish.bas's `instr(card$,upper$(c$))`.
pub fn parse_instr<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (_, mut space_a, _) = (Caseless("INSTR"), parse_basic_space0, '(').parse_next(input)?;

    let mut tokens = vec![BasicToken::PrefixedToken(BasicTokenPrefixed::Instr)];
    tokens.append(&mut space_a);
    tokens.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharOpenParenthesis
    ));

    // Optional leading numeric start position, only present when followed
    // by a comma (otherwise this is the 2-argument form and what looks
    // like a start position is actually the haystack string expression).
    let checkpoint = input.checkpoint();
    match (
        parse_numeric_expression(NumericExpressionConstraint::None),
        parse_comma
    )
        .parse_next(input)
    {
        Ok((mut start, mut comma)) => {
            tokens.append(&mut start);
            tokens.append(&mut comma);
        },
        Err(_) => input.reset(&checkpoint)
    }

    let (mut haystack, mut comma2, mut needle, close) = (
        cut_err(parse_string_expression.context(StrContext::Label("Haystack string expected"))),
        cut_err(parse_comma.context(StrContext::Label("Missing ','"))),
        cut_err(parse_string_expression.context(StrContext::Label("Needle string expected"))),
        cut_err(')'.context(StrContext::Label("Missing ')'")))
    )
        .parse_next(input)?;

    tokens.append(&mut haystack);
    tokens.append(&mut comma2);
    tokens.append(&mut needle);
    tokens.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(close)));

    Ok(tokens)
}

/// BIN$(number[,width])
/// Converts a number to its binary string representation with optional width
fn parse_bin_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_number_to_string_with_width("BIN$", BasicTokenPrefixed::BinDollar).parse_next(input)
}

/// `name(number[,width])`: BIN$ and HEX$
fn parse_number_to_string_with_width<'src>(
    name: &'static str,
    token: BasicTokenPrefixed
) -> impl Fn(&mut &'src str) -> BasicSeveralTokensResult<'src> {
    move |input: &mut &'src str| {
        let (code, mut space_a, open) = (
            Caseless(name).map(|_| BasicToken::PrefixedToken(token)),
            parse_basic_space0,
            '('
        )
            .parse_next(input)?;

        let mut expr = cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("Number expected"))
        )
        .parse_next(input)?;

        // Optional second parameter: width
        let opt_width = opt((parse_comma, parse_command_numeric_argument)).parse_next(input)?;

        let close = cut_err(')'.context(StrContext::Label("Missing ')'"))).parse_next(input)?;

        let mut res = Vec::new();
        res.push(code);
        res.append(&mut space_a);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(open)));
        res.append(&mut expr);

        if let Some((mut comma, mut width)) = opt_width {
            res.append(&mut comma);
            res.append(&mut width);
        }

        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(close)));

        Ok(res)
    }
}

/// DEC$(number, format)
/// Converts a number to its decimal string representation with formatting
fn parse_dec_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_numeric_function(
        "DEC$",
        BasicToken::PrefixedToken(BasicTokenPrefixed::DecDollar),
        NumericExpressionConstraint::None
    )
    .parse_next(input)
}

/// HEX$(number[,width])
/// Converts a number to its hexadecimal string representation with optional width
fn parse_hex_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_number_to_string_with_width("HEX$", BasicTokenPrefixed::HexDollar).parse_next(input)
}

/// STRING$(count, string)
/// Returns a string composed of 'count' repetitions of the first character of 'string'
fn parse_string_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (
        code,
        mut space_a,
        _open,
        mut count,
        mut space_b,
        _comma,
        mut space_c,
        mut string,
        mut space_d,
        _close
    ) = (
        Caseless("STRING$").map(|_| BasicToken::PrefixedToken(BasicTokenPrefixed::StringDollar)),
        parse_basic_space0,
        '(',
        cut_err(
            parse_numeric_expression(NumericExpressionConstraint::None)
                .context(StrContext::Label("numeric expression"))
        ),
        parse_basic_space0,
        cut_err(','.context(StrContext::Label(","))),
        parse_basic_space0,
        cut_err(parse_string_expression.context(StrContext::Label("string expression"))),
        parse_basic_space0,
        cut_err(')'.context(StrContext::Label(")")))
    )
        .parse_next(input)?;

    let mut result = Vec::new();
    result.push(code);
    result.append(&mut space_a);
    result.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharOpenParenthesis
    ));
    result.append(&mut count);
    result.append(&mut space_b);
    result.push(BasicToken::SimpleToken(BasicTokenNoPrefix::CharComma));
    result.append(&mut space_c);
    result.append(&mut string);
    result.append(&mut space_d);
    result.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharCloseParenthesis
    ));
    Ok(result)
}

/// INKEY$(timeout)
/// Reads a character from the keyboard with optional timeout
fn parse_inkey_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_numeric_function(
        "INKEY$",
        BasicToken::PrefixedToken(BasicTokenPrefixed::InkeyDollar),
        NumericExpressionConstraint::None
    )
    .parse_next(input)
}

/// COPYCHR$(#stream)
/// Returns the character at the current cursor position of the specified stream (0-9)
fn parse_copychar_dollar<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    let (code, mut space_a, _open, mut stream, _close) = (
        Caseless("COPYCHR$").map(|_| BasicToken::PrefixedToken(BasicTokenPrefixed::CopycharDollar)),
        parse_basic_space0,
        '(',
        parse_canal, // Parse #0, #1, etc.
        cut_err(')'.context(StrContext::Label("Missing ')'")))
    )
        .parse_next(input)?;

    let mut res = vec![code];
    res.append(&mut space_a);
    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharOpenParenthesis
    ));
    res.append(&mut stream);
    res.push(BasicToken::SimpleToken(
        BasicTokenNoPrefix::CharCloseParenthesis
    ));
    Ok(res)
}

fn parse_any_numeric_function<'code>(
    name: &'static str,
    code: BasicToken,
    constraint: NumericExpressionConstraint
) -> impl Fn(&mut &'code str) -> BasicSeveralTokensResult<'code> {
    move |input: &mut &'code str| -> BasicSeveralTokensResult<'code> {
        let (code, mut space_a, open, mut expr, close) = (
            Caseless(name).map(|_| code.clone()),
            parse_basic_space0,
            '(',
            cut_err(
                parse_numeric_expression(constraint).context(StrContext::Label("Wrong parameter"))
            )
            .context(StrContext::Label("Wrong parameter")),
            cut_err(')'.context(StrContext::Label("Missing ')'")))
        )
            .parse_next(input)?;

        let mut res = Vec::new();
        res.push(code);
        res.append(&mut space_a);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(open)));
        res.append(&mut expr);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(close)));

        Ok(res)
    }
}

// pub fn parse_abs<'src>(input:&mut  &'src str) -> BasicSeveralTokensResult<'src>{
// parse_any_numeric_function(
// "ABS",
// BasicToken::PrefixedToken(BasicTokenPrefixed::Abs)
// )(input)
// }

fn parse_any_two_arg_numeric_function<'code>(
    name: &'static str,
    code: BasicToken,
    constraint: NumericExpressionConstraint
) -> impl Fn(&mut &'code str) -> BasicSeveralTokensResult<'code> {
    move |input: &mut &'code str| -> BasicSeveralTokensResult<'code> {
        let (code, mut space_a, open, mut expr1, comma, mut expr2, close) = (
            Caseless(name).map(|_| code.clone()),
            parse_basic_space0,
            '(',
            cut_err(
                parse_numeric_expression(constraint)
                    .context(StrContext::Label("Wrong first parameter"))
            ),
            cut_err(','.context(StrContext::Label("Missing ',' between arguments"))),
            cut_err(
                parse_numeric_expression(constraint)
                    .context(StrContext::Label("Wrong second parameter"))
            ),
            cut_err(')'.context(StrContext::Label("Missing ')'")))
        )
            .parse_next(input)?;

        let mut res = Vec::new();
        res.push(code);
        res.append(&mut space_a);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(open)));
        res.append(&mut expr1);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(comma)));
        res.append(&mut expr2);
        res.push(BasicToken::SimpleToken(BasicTokenNoPrefix::from(close)));

        Ok(res)
    }
}

// MIN and MAX functions (two-argument numeric functions)
pub fn parse_min<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_two_arg_numeric_function(
        "MIN",
        BasicToken::PrefixedToken(BasicTokenPrefixed::Min),
        NumericExpressionConstraint::None
    )(input)
}

pub fn parse_max<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_two_arg_numeric_function(
        "MAX",
        BasicToken::PrefixedToken(BasicTokenPrefixed::Max),
        NumericExpressionConstraint::None
    )(input)
}

/// TEST(x,y) - the pixel colour at (x,y). Two arguments, not one: this was
/// wired up via the single-argument `generate_numeric_functions!` macro,
/// which made `TEST(x+1,y+1)` an unparseable "Missing ')'" error on the
/// first comma.
pub fn parse_test<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_two_arg_numeric_function(
        "TEST",
        BasicToken::PrefixedToken(BasicTokenPrefixed::Test),
        NumericExpressionConstraint::None
    )(input)
}

/// TESTR(x,y) - like TEST, but relative to the graphics cursor. Same
/// two-argument fix as TEST.
pub fn parse_testr<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_two_arg_numeric_function(
        "TESTR",
        BasicToken::PrefixedToken(BasicTokenPrefixed::Teststr),
        NumericExpressionConstraint::None
    )(input)
}

pub fn parse_round<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_any_two_arg_numeric_function(
        "ROUND",
        BasicToken::PrefixedToken(BasicTokenPrefixed::Round),
        NumericExpressionConstraint::None
    )(input)
}

/// Parses a niladic prefixed keyword: no parentheses, no argument, and
/// (unlike every parenthesised function here) needs its own word-boundary
/// check since nothing after it marks where it ends.
fn parse_niladic_prefixed<'code>(
    name: &'static str,
    code: BasicTokenPrefixed
) -> impl Fn(&mut &'code str) -> BasicSeveralTokensResult<'code> {
    move |input: &mut &'code str| {
        (
            Caseless(name),
            peek(cpclib_common::winnow::combinator::not(one_of((
                'a'..='z',
                'A'..='Z',
                '0'..='9',
                '_'
            ))))
        )
            .map(|_| vec![BasicToken::PrefixedToken(code)])
            .parse_next(input)
    }
}

/// PI - the built-in constant. Previously unrecognised entirely: with no
/// keyword parser for it, "PI" fell through to being parsed as a bare
/// variable reference, silently different from what a real CPC tokenises
/// it as - confirmed against a real emulator's own re-save of
/// `theta=PI/2`.
pub fn parse_pi<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_niladic_prefixed("PI", BasicTokenPrefixed::Pi)(input)
}

/// TIME - the built-in frame counter, as in `RANDOMIZE TIME`. Same bug as
/// PI: previously unrecognised, so it silently parsed as a bare variable
/// reference - confirmed against a real emulator's own re-save of
/// `RANDOMIZE TIME`.
pub fn parse_time<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    parse_niladic_prefixed("TIME", BasicTokenPrefixed::Time)(input)
}

/// The values read without parentheses: PI, TIME, and RND, HIMEM, ERR,
/// ERL, EOF, DERR (RND also takes an argument in parentheses, tried
/// before). Without this, a bare RND or HIMEM parsed as a variable of that
/// name - checked against a 6128's own tokenisation of `X=RND*100`.
pub fn parse_niladic_functions<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
    alt((
        parse_pi,
        parse_time,
        parse_niladic_prefixed("RND", BasicTokenPrefixed::Rnd),
        parse_niladic_prefixed("HIMEM", BasicTokenPrefixed::Himem),
        parse_niladic_prefixed("DERR", BasicTokenPrefixed::Derr),
        parse_niladic_prefixed("ERR", BasicTokenPrefixed::Err),
        parse_niladic_prefixed("EOF", BasicTokenPrefixed::Eof),
        (
            Caseless("ERL"),
            peek(cpclib_common::winnow::combinator::not(one_of((
                'a'..='z',
                'A'..='Z',
                '0'..='9',
                '_'
            ))))
        )
            .map(|_| vec![BasicToken::SimpleToken(BasicTokenNoPrefix::Erl)])
    ))
    .parse_next(input)
}

macro_rules! generate_numeric_functions {
    ( $(
        $const:ty | $kind:ident => {
            $($name:ident: $code:expr_2021),+
        }
      )+

    )=> {$(
            $(paste! {
                pub fn [<parse_ $name:lower>]<'src>(input: &mut &'src str) -> BasicSeveralTokensResult<'src> {
                        parse_any_numeric_function(
                            stringify!($name),
                            $code,
                            $const
                        ).parse_next(input)
                }
            })+


            paste! {
                    // Removed macro-generated parse_all_generated_numeric_functions_*; use manual version below
            }
        )+
};
}

// Generate all the functions that consume a numerical expression
generate_numeric_functions! {

    NumericExpressionConstraint::None | any  => {
        ABS: BasicToken::PrefixedToken(BasicTokenPrefixed::Abs),
        ATN: BasicToken::PrefixedToken(BasicTokenPrefixed::Atn),
        CINT: BasicToken::PrefixedToken(BasicTokenPrefixed::Cint),
        COS: BasicToken::PrefixedToken(BasicTokenPrefixed::Cos),
        CREAL: BasicToken::PrefixedToken(BasicTokenPrefixed::Creal),
        EXP: BasicToken::PrefixedToken(BasicTokenPrefixed::Exp),
        FIX: BasicToken::PrefixedToken(BasicTokenPrefixed::Fix),
        FRE: BasicToken::PrefixedToken(BasicTokenPrefixed::Fre),
        INP: BasicToken::PrefixedToken(BasicTokenPrefixed::Inp),
        INT: BasicToken::PrefixedToken(BasicTokenPrefixed::Int),
        LOG: BasicToken::PrefixedToken(BasicTokenPrefixed::Log),
        LOG10: BasicToken::PrefixedToken(BasicTokenPrefixed::Log10),
        PEEK: BasicToken::PrefixedToken(BasicTokenPrefixed::Peek),
        SGN: BasicToken::PrefixedToken(BasicTokenPrefixed::Sign),
        SIN: BasicToken::PrefixedToken(BasicTokenPrefixed::Sin),
        SQ: BasicToken::PrefixedToken(BasicTokenPrefixed::Sq),
        SQR: BasicToken::PrefixedToken(BasicTokenPrefixed::Sqr)
    }
} // <-- Properly terminate macro invocation
// Manual expansion for winnow v1 compatibility (no tuple > 10)
#[allow(clippy::needless_lifetimes)]
pub fn parse_all_generated_numeric_functions_any<'src>(
    input: &mut &'src str
) -> BasicSeveralTokensResult<'src> {
    // 17 functions, so split into two groups
    let group1 = alt((
        parse_abs,
        parse_atn,
        parse_cint,
        parse_cos,
        parse_creal,
        parse_exp,
        parse_fix,
        parse_fre,
        parse_inp
    ));
    let group2 = alt((
        parse_int,
        parse_log,
        parse_log10,
        parse_peek,
        parse_sgn,
        parse_sin,
        parse_sq,
        parse_sqr
    ));
    alt((group1, group2)).parse_next(input)
}

#[allow(clippy::needless_lifetimes)]
pub fn parse_all_generated_numeric_functions_any2<'src>(
    input: &mut &'src str
) -> BasicSeveralTokensResult<'src> {
    alt((
        parse_remain,
        parse_rnd,
        parse_tan,
        parse_test,
        parse_testr,
        parse_unt,
        parse_xpos,
        parse_ypos,
        parse_instr
    ))
    .parse_next(input)
}

#[allow(clippy::needless_lifetimes)]
pub fn parse_all_generated_numeric_functions_int<'src>(
    input: &mut &'src str
) -> BasicSeveralTokensResult<'src> {
    alt((
        parse_derr,
        parse_eof,
        parse_err,
        parse_himem,
        parse_inkey,
        parse_joy,
        parse_pos,
        parse_time,
        parse_vpos
    ))
    .parse_next(input)
}

generate_numeric_functions! {
    NumericExpressionConstraint::None | any2  => {
        REMAIN: BasicToken::PrefixedToken(BasicTokenPrefixed::Remain),
        RND: BasicToken::PrefixedToken(BasicTokenPrefixed::Rnd),
        TAN: BasicToken::PrefixedToken(BasicTokenPrefixed::Tan),
        UNT: BasicToken::PrefixedToken(BasicTokenPrefixed::Unt),
        XPOS: BasicToken::PrefixedToken(BasicTokenPrefixed::Xpos),
        YPOS: BasicToken::PrefixedToken(BasicTokenPrefixed::Ypos)
    }
}

generate_numeric_functions! {
    NumericExpressionConstraint::Integer | int => {
        DERR: BasicToken::PrefixedToken(BasicTokenPrefixed::Derr),
        EOF: BasicToken::PrefixedToken(BasicTokenPrefixed::Eof),
        ERR: BasicToken::PrefixedToken(BasicTokenPrefixed::Err),
        HIMEM: BasicToken::PrefixedToken(BasicTokenPrefixed::Himem),
        INKEY:  BasicToken::PrefixedToken(BasicTokenPrefixed::Inkey),
        JOY:  BasicToken::PrefixedToken(BasicTokenPrefixed::Joy),
        POS: BasicToken::PrefixedToken(BasicTokenPrefixed::Pos),
        VPOS: BasicToken::PrefixedToken(BasicTokenPrefixed::Vpos)
    }
}

/// Convert f64 to Amstrad BASIC floating-point format
/// Delegates to BasicFloat::try_from()
pub fn f64_to_amstrad_float(nb: f64) -> Result<BasicFloat, BasicError> {
    BasicFloat::try_from(nb)
}

pub fn parse_floating_point<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    // The integer part is optional - Locomotive BASIC accepts ".9" as a
    // literal (equivalent to "0.9"), not just "0.9" itself. An exponent
    // (`1E3`, `1.5E-3`, `.5E2`) always makes a float, even for an integral
    // value: the ROM stores `PRINT 1E3` as `1F 00 00 00 7A 8A`.
    let exponent = || {
        (
            one_of(['e', 'E']),
            opt(one_of(['+', '-'])),
            take_while(1.., '0'..='9')
        )
    };
    let float_str = (
        opt('-'),
        alt((
            (
                take_while(0.., '0'..='9'), // Integer part
                '.',
                take_while(1.., '0'..='9'), // Fractional part (no limit)
                opt(exponent())
            )
                .void(),
            (take_while(1.., '0'..='9'), exponent()).void()
        ))
    )
        .take()
        .parse_next(input)?;

    match BasicFloat::try_from(float_str) {
        Ok(basic_float) => {
            Ok(BasicToken::Constant(
                BasicTokenNoPrefix::ValueFloatingPoint,
                BasicValue::Float(basic_float)
            ))
        },
        Err(_) => Err(ErrMode::Cut(ContextError::new()))
    }
}

pub fn parse_integer_value_16bits<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    alt((
        parse_binary_value_16bits,
        parse_hexadecimal_value_16bits,
        parse_decimal_value_16bits
    ))
    .parse_next(input)
}

/// Parse a binary value with &X prefix
pub fn parse_binary_value_16bits<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    (opt('-'), preceded(Caseless("&x"), bin_u16_inner))
        .map(|(neg, val)| {
            let val = val as i16;

            BasicToken::Constant(
                BasicTokenNoPrefix::ValueIntegerBinary16bits,
                BasicValue::new_integer(if neg.is_some() { -val } else { val })
            )
        })
        .parse_next(input)
}

/// Parse an hexadecimal value
pub fn parse_hexadecimal_value_16bits<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    (
        opt('-'),
        preceded(alt((Caseless("&h"), "&")), hex_u16_inner)
    )
        .map(|(neg, val)| {
            let val = val as i16;

            BasicToken::Constant(
                BasicTokenNoPrefix::ValueIntegerHexadecimal16bits,
                BasicValue::new_integer(if neg.is_some() { -val } else { val })
            )
        })
        .parse_next(input)
}

/// A decimal literal, encoded as the ROM's own tokeniser does wherever it
/// appears (assignment, command or function argument alike - checked by
/// typing lines on a 6128 and reading back what BASIC stored): `0`-`9` are
/// the one-byte `ConstantNumber0`..`9`, `10`-`255`
/// `ValueIntegerDecimal8bits`, up to `32767` `ValueIntegerDecimal16bits`,
/// and larger values a `ValueFloatingPoint` (`POKE 49152,1` stores
/// `1F 00 00 00 40 90`). The ROM keeps a leading `-` as its own operator
/// token; a `-` reaching this parser keeps the 16-bit form.
pub fn parse_decimal_value_16bits<'src>(input: &mut &'src str) -> BasicOneTokenResult<'src> {
    (
        opt('-'),
        terminated(dec_u16_inner, cpclib_common::winnow::combinator::not('.'))
    )
        .map(|(neg, val)| {
            if neg.is_none() {
                if let Some(kind) = BasicTokenNoPrefix::for_small_value(val) {
                    return BasicToken::Constant(kind, BasicValue::new_integer(val as i16));
                }
                if val <= 0xFF {
                    return BasicToken::Constant(
                        BasicTokenNoPrefix::ValueIntegerDecimal8bits,
                        BasicValue::new_integer_by_bytes(val as u8, 0)
                    );
                }
                if val > i16::MAX as u16 {
                    return BasicToken::Constant(
                        BasicTokenNoPrefix::ValueFloatingPoint,
                        BasicValue::Float(BasicFloat::from_f64(val as f64))
                    );
                }
            }
            let val = val as i16;
            BasicToken::Constant(
                BasicTokenNoPrefix::ValueIntegerDecimal16bits,
                BasicValue::new_integer(if neg.is_some() { -val } else { val })
            )
        })
        .parse_next(input)
}

/// The same as [`parse_decimal_value_16bits`], which now always uses the
/// ROM's compact forms; kept for the `AssignmentValue` callers.
pub fn parse_decimal_value_16bits_compact<'src>(
    input: &mut &'src str
) -> BasicOneTokenResult<'src> {
    parse_decimal_value_16bits(input)
}

/// Parse binary digits (0-1) into a u16 value
#[inline]
pub fn bin_u16_inner(input: &mut &str) -> ModalResult<u16, ContextError> {
    cpclib_common::winnow::token::take_while(1..=16, ('0', '1'))
        .map(|parsed: &str| {
            let mut res = 0_u32;
            for digit in parsed.chars() {
                let value = if digit == '1' { 1 } else { 0 };
                res = value + (res * 2);
            }
            res
        })
        .verify(|res| *res <= u32::from(u16::MAX))
        .map(|res| res as u16)
        .parse_next(input)
}

/// XXX stolen to the asm parser
#[inline]
pub fn hex_u16_inner(input: &mut &str) -> ModalResult<u16, ContextError> {
    cpclib_common::winnow::token::take_while(1..=4, AsChar::is_hex_digit)
        .map(|parsed: &str| {
            let mut res = 0_u32;
            for digit in parsed.chars() {
                let value = digit.to_digit(16).unwrap_or(0);
                res = value + (res * 16);
            }
            res
        })
        .verify(|res| *res < u32::from(u16::MAX))
        .map(|res| res as u16)
        .parse_next(input)
}

/// XXX stolen to the asm parser
#[inline]
pub fn dec_u16_inner(input: &mut &str) -> ModalResult<u16, ContextError> {
    cpclib_common::winnow::token::take_while(1.., '0'..='9')
        .verify(|parsed: &str| parsed.len() <= 5)
        .map(|parsed: &str| {
            let mut res = 0_u32;
            for e in parsed.chars() {
                let digit = e;
                let value = digit.to_digit(10).unwrap_or(0);
                res = value + (res * 10);
            }
            res
        })
        .verify(|nb| *nb <= u32::from(u16::MAX))
        .map(|nb| nb as u16)
        .parse_next(input)
}

pub fn test_parse<'code, P: ModalParser<&'code str, Vec<BasicToken>, ContextError>>(
    mut parser: P,
    code: &'code str
) -> BasicLine {
    let tokens = dbg!(parser.parse(code)).expect("Parse issue");

    BasicLine {
        line_number: 10,
        tokens,
        forced_length: None
    }
}

pub fn test_parse1<'code, P: ModalParser<&'code str, BasicToken, ContextError>>(
    mut parser: P,
    code: &'code str
) -> BasicLine {
    let tokens = dbg!(parser.parse(code)).expect("Parse issue");

    BasicLine {
        line_number: 10,
        tokens: vec![tokens],
        forced_length: None
    }
}

pub fn test_parse_and_compare<'code, P: ModalParser<&'code str, Vec<BasicToken>, ContextError>>(
    parser: P,
    code: &'code str,
    bytes: &[u8]
) {
    let prog = test_parse(parser, code);
    assert_eq!(bytes, prog.tokens_as_bytes().as_slice())
}

#[cfg(test)]
mod test {
    use crate::string_parser::*;

    #[test]
    fn check_number() {
        assert!(dbg!(dec_u16_inner(&mut "10")).is_ok());

        assert!(dbg!(parse_floating_point(&mut "67.98")).is_ok());
        assert!(dbg!(parse_floating_point(&mut "-67.98")).is_ok());

        match hex_u16_inner(&mut "1234") {
            Ok(value) => {
                println!("{:x}", &value);
                assert_eq!(0x1234, value);
            },
            Err(e) => {
                panic!("{:?}", e);
            }
        }

        match parse_hexadecimal_value_16bits(&mut "&1234") {
            Ok(value) => {
                println!("{:?}", &value);
                let bytes = value.as_bytes();
                assert_eq!(
                    bytes[0],
                    BasicTokenNoPrefix::ValueIntegerHexadecimal16bits as u8
                );
                assert_eq!(bytes[1], 0x34);
                assert_eq!(bytes[2], 0x12);
            },
            Err(e) => {
                panic!("{:?}", e);
            }
        }
    }

    #[test]
    fn a_stream_alone_is_printed_to() {
        for code in [
            "10 PRINT #8\n",
            "10 PRINT #8:PRINT 1\n",
            "10 PRINT #8 \n",
            "10 PRINT #8' end\n",
            "10 IF a THEN PRINT #8 ELSE END\n"
        ] {
            check_line_tokenisation(code);
        }
        assert!(parse_basic_line.parse("10 PRINT #8 1\n").is_err());
    }

    /// Any numeric expression goes where a statement wants an integer.
    #[test]
    fn statements_take_real_variables() {
        let mut refused = Vec::new();
        for statement in [
            "SOUND 1,note,20",
            "SOUND 1,note*2,ln/3,vol,ev,et,no",
            "SOUND c(i),p(i),d(i)",
            "POKE ad+i,v",
            "WAIT p,m,x",
            "MEMORY top",
            "WINDOW #1,x,x+w,y,y+h",
            "WINDOW SWAP a,b",
            "SYMBOL n,a,b,c,d,e,f,g,h",
            "SYMBOL AFTER n",
            "SPEED INK a,b",
            "SPEED KEY a,b",
            "SPEED WRITE a",
            "GRAPHICS PEN p,b",
            "GRAPHICS PAPER p",
            "KEY k,a$",
            "KEY DEF k,r,n,s,c",
            "LOCATE #w,x,y",
            "FILL p",
            "CURSOR a,b",
            "PLOT x,y,p,m",
            "ORIGIN x,y,l,r,t,b",
            "OUT p,v",
            "ERROR e",
            "CALL ad",
            "PRINT #w,x",
            "KEY 139,\"run\"+CHR$(13)",
            "TAG #c",
            "BORDER a,b",
            "INK p,a,b",
            "EVERY d,n GOSUB 100",
            "AFTER d*50 GOSUB 100",
            "ENV n,a,b,c",
            "ENT n,a,b,c",
            "KEY DEF k,r",
            "ZONE z",
            "WIDTH w",
            "MASK m",
            "RELEASE c"
        ] {
            let code = format!("10 {statement}\n");
            if parse_basic_line.parse(code.as_str()).is_err() {
                refused.push(statement);
            }
        }
        assert!(refused.is_empty(), "{refused:?}");
    }

    /// `NOT` keeps the parenthesis and the spaces that follow it.
    #[test]
    fn signs_and_nots_before_a_value() {
        let text = |code: &str| {
            let line = parse_basic_line
                .parse(code)
                .unwrap_or_else(|e| panic!("{code}: {e:?}"));
            line.tokens()
                .iter()
                .map(|token| token.to_string())
                .collect::<String>()
        };
        for expression in [
            "NOT(b)",
            "NOT b",
            "NOT -b",
            "-NOT b",
            "- b",
            "1+NOT b",
            "c*-b",
            "NOT(b=1) AND c",
            "NOT NOT b"
        ] {
            assert_eq!(
                text(&format!("10 a={expression}\n")).trim_start(),
                format!("a={expression}")
            );
        }
        for condition in ["NOT(b=1) THEN 20", "NOT b=1 AND NOT(c=2) THEN 20"] {
            assert_eq!(
                text(&format!("10 IF {condition}\n")).trim_start(),
                format!("IF {condition}")
            );
        }
    }

    fn check_line_tokenisation(code: &str) -> BasicLine {
        let res = parse_basic_line.parse(code);
        match res {
            Ok(line) => {
                println!("{:?}", &line);
                line
            },
            Err(e) => {
                panic!("{:?}", e);
            }
        }
    }

    #[allow(dead_code)]
    fn check_token_tokenisation(code: &str) {
        let res = parse_instruction.parse(code);
        match res {
            Ok(line) => {
                println!("{} => {:?}", code, &line);
            },
            Err(e) => {
                panic!("{:?}", e);
            }
        }
    }

    #[test]
    fn test_if_line() {
        let line1 = parse_basic_line.parse("10 IF A THEN\n");
        match line1 {
            Ok(l) => {
                println!("Parsed simple IF: {:?}", l);
            },
            Err(e) => {
                panic!("Failed to parse simple IF: {:?}", e);
            }
        }

        let line2 = parse_basic_line.parse("10 IF A>5 THEN\n");
        match line2 {
            Ok(l) => {
                println!("Parsed IF with >: {:?}", l);
            },
            Err(e) => {
                panic!("Failed to parse IF with >: {:?}", e);
            }
        }

        // Test with colon separator (correct Locomotive BASIC syntax)
        let line3 = parse_basic_line.parse("10 IF A>5 THEN: GOTO 20\n");
        match line3 {
            Ok(l) => {
                println!("Parsed IF with THEN: GOTO: {:?}", l);
            },
            Err(e) => {
                panic!("Failed to parse IF with THEN: GOTO: {:?}", e);
            }
        }
    }

    #[test]
    fn test_if_direct() {
        let mut input = "IF A>5 THEN ";
        let res = parse_if.parse_next(&mut input);
        match res {
            Ok(tokens) => {
                println!("IF tokens: {:?}", &tokens);
                println!("Remaining input: {:?}", input);
            },
            Err(e) => {
                panic!("IF parse failed: {:?}", e);
            }
        }
    }

    #[test]
    fn test_lines() {
        check_line_tokenisation("10 RUN\"BLIGHT.001\n");
        check_line_tokenisation("10 call &0\n");
        check_line_tokenisation("10 call &0  \n");
        check_line_tokenisation("10 call &0: call &0\n");

        // Screen/Display statements
        check_line_tokenisation("10 MODE 0\n");
        check_line_tokenisation("10 MODE 1\n");
        check_line_tokenisation("10 CLS\n");
        check_line_tokenisation("10 CLS #1\n");
        check_line_tokenisation("10 LOCATE 1,1\n");
        check_line_tokenisation("10 LOCATE #1, 10, 20\n");
        check_line_tokenisation("10 INK 0,1\n");
        check_line_tokenisation("10 INK 0,1,26\n");
        check_line_tokenisation("10 BORDER 0\n");
        check_line_tokenisation("10 BORDER 0,1\n");
        check_line_tokenisation("10 PEN 1\n");
        check_line_tokenisation("10 PEN #1, 2\n");
        check_line_tokenisation("10 PAPER 0\n");
        check_line_tokenisation("10 PAPER #1, 0\n");

        // Control flow statements
        check_line_tokenisation("10 GOTO 100\n");
        check_line_tokenisation("10 GOSUB 1000\n");
        check_line_tokenisation("10 RETURN\n");
        check_line_tokenisation("10 END\n");
        check_line_tokenisation("10 STOP\n");
        check_line_tokenisation("10 FOR I=1 TO 10\n");
        check_line_tokenisation("10 FOR I=1 TO 10 STEP 2\n");
        check_line_tokenisation("10 NEXT\n");
        check_line_tokenisation("10 NEXT I\n");
        // check_line_tokenisation("10 IF A=1 THEN PRINT A\n");  // TODO: Need to parse logical expressions
        // check_line_tokenisation("10 WHILE A<10\n");  // TODO: Need to parse logical expressions
        check_line_tokenisation("10 WEND\n");

        // Graphics statements
        check_line_tokenisation("10 DRAW 100,200\n");
        check_line_tokenisation("10 DRAW 100,200,1\n");
        check_line_tokenisation("10 DRAWR 10,20\n");
        check_line_tokenisation("10 MOVE 100,200\n");
        check_line_tokenisation("10 MOVER 10,20\n");
        check_line_tokenisation("10 PLOT 100,200\n");
        check_line_tokenisation("10 PLOTR 10,20\n");
        check_line_tokenisation("10 CLG\n");
        check_line_tokenisation("10 CLG 1\n");
        check_line_tokenisation("10 ORIGIN 0,0\n");

        // Data/Memory statements
        check_line_tokenisation("10 DATA 1,2,3\n");
        check_line_tokenisation("10 READ A,B,C\n");
        check_line_tokenisation("10 RESTORE\n");
        check_line_tokenisation("10 RESTORE 100\n");
        check_line_tokenisation("10 DIM A(10)\n");
        check_line_tokenisation("10 POKE 16384,255\n");
        check_line_tokenisation("10 OUT 49152,0\n");
        // a variable as OUT's value, alone or before another statement (bemu's Willy listings)
        check_line_tokenisation("10 OUT &FEBC,r\n");
        check_line_tokenisation("10 OUT &FEBC,r:OUT &FEBD,v\n");
        check_line_tokenisation("10 OUT 1,r:PRINT 2\n");
        check_line_tokenisation("10 a=r:OUT &FEBD,v\n");
        check_line_tokenisation("10 PRINT HEX$(a,2)\n");
        check_line_tokenisation("10 a=INP(&FEAD):OUT &FEAD,&3F:b=INP(&FEAD)\n");
        check_line_tokenisation("10 ERASE A\n");
        check_line_tokenisation("10 SWAP A,B\n");

        // File operations
        check_line_tokenisation("10 LOAD\"TEST\"\n");
        check_line_tokenisation("10 LOAD\"TEST\",16384\n");
        check_line_tokenisation("10 SAVE\"TEST\"\n");
        check_line_tokenisation("10 NEW\n");
        check_line_tokenisation("10 CLEAR\n");

        // Math/Misc
        check_line_tokenisation("10 DEG\n");
        check_line_tokenisation("10 RAD\n");
        check_line_tokenisation("10 RANDOMIZE\n");
        check_line_tokenisation("10 RANDOMIZE 123\n");
        check_line_tokenisation("10 SOUND 1,100,20\n");

        // Program control
        check_line_tokenisation("10 ON X GOTO 100,200,300\n");
        check_line_tokenisation("10 ON X GOSUB 1000,2000\n");
        check_line_tokenisation("10 RESUME\n");
        check_line_tokenisation("10 RESUME NEXT\n");
        check_line_tokenisation("10 ERROR 1\n");
        check_line_tokenisation("10 CONT\n");

        // Utilities
        check_line_tokenisation("10 LIST\n");
        check_line_tokenisation("10 DELETE 10-100\n");
        check_line_tokenisation("10 TRON\n");
        check_line_tokenisation("10 TROFF\n");
        check_line_tokenisation("10 SYMBOL 65,1,2,3,4,5,6,7,8\n");
        check_line_tokenisation("10 MEMORY 32000\n");
        check_line_tokenisation("10 CURSOR\n");
        check_line_tokenisation("10 CURSOR 1\n");
        check_line_tokenisation("10 TAG\n");
        check_line_tokenisation("10 TAGOFF\n");
        check_line_tokenisation("10 WAIT 49152,255\n");
        check_line_tokenisation("10 WINDOW 1,40,1,25\n");
        check_line_tokenisation("10 DEFINT A-Z\n");

        // New file operations
        check_line_tokenisation("10 CAT\n");
        check_line_tokenisation("10 CHAIN\"PROGRAM\"\n");
        check_line_tokenisation("10 CHAIN\"PROGRAM\",1000\n");
        check_line_tokenisation("10 MERGE\"DATA\"\n");
        check_line_tokenisation("10 OPENIN\"INPUT.DAT\"\n");
        check_line_tokenisation("10 OPENOUT\"OUTPUT.DAT\"\n");
        check_line_tokenisation("10 CLOSEIN\n");
        check_line_tokenisation("10 CLOSEOUT\n");

        // Sound envelopes
        check_line_tokenisation("10 ENT 1,10,20,30\n");
        check_line_tokenisation("10 ENV 2,5,15\n");
        check_line_tokenisation("10 RELEASE 1\n");

        // Input/Output - TODO: Some need more complex parsing
        // check_line_tokenisation("10 LINE INPUT A$\n");
        check_line_tokenisation("10 KEY 1,\"TEST\"\n");
        check_line_tokenisation("10 KEY DEF 0,1,50\n");
        check_line_tokenisation("10 ZONE 10\n");
        check_line_tokenisation("10 WIDTH 40\n");
        check_line_tokenisation("10 WRITE A,B,C\n");

        // Misc
        check_line_tokenisation("10 EI\n");
        check_line_tokenisation("10 DI\n");
        // check_line_tokenisation("10 MID$(A$,1,5)=\"HELLO\"\n");

        // Expressions with operators
        check_line_tokenisation("10 PRINT A+B\n");
        check_line_tokenisation("10 PRINT X*2\n");
        check_line_tokenisation("10 PRINT A+B*C\n");
        check_line_tokenisation("10 PRINT N-1\n");
        check_line_tokenisation("10 PRINT X/2\n");
        check_line_tokenisation("10 PRINT 2^8\n");
        check_line_tokenisation("10 PRINT 100\\3\n");
        check_line_tokenisation("10 PRINT 10 MOD 3\n");

        // IF/WHILE with comparison operators (using colon separator for multi-statement lines)
        check_line_tokenisation("10 IF A>5 THEN: PRINT A\n");
        check_line_tokenisation("10 IF A<10 THEN: PRINT A\n");
        check_line_tokenisation("10 IF A=B THEN: PRINT A\n");
        check_line_tokenisation("10 IF A<>B THEN: PRINT A\n");
        check_line_tokenisation("10 IF A>=10 THEN: PRINT A\n");
        check_line_tokenisation("10 IF A<=100 THEN: PRINT A\n");
        check_line_tokenisation("10 IF A>5 AND B<10 THEN: GOTO 100\n");
        check_line_tokenisation("10 IF X=1 OR Y=2 THEN: GOSUB 200\n");
        check_line_tokenisation("10 WHILE N<100\n");
        check_line_tokenisation("10 WHILE A>0 AND B<100\n");
    }

    #[test]
    fn test_decimal_assignment() {
        check_line_tokenisation("10 a=9.5\n");
        check_line_tokenisation("10 gn=9.8\n");
        // check_line_tokenisation("10 gn=9.80665\n"); // TODO: investigate why this specific number fails
    }

    #[test]
    fn test_line_input_isolated() {
        check_line_tokenisation("30 LINE INPUT \"test\",a$\n"); // With space after INPUT
        check_line_tokenisation("30 LINE INPUT#9,a$\n"); // With #9 (no space)
    }

    #[test]
    fn test_print_string_var() {
        check_line_tokenisation("10 PRINT a$\n");
    }

    #[test]
    fn test_hello_world() {
        check_line_tokenisation("100 PRINT \"Hello World!\"\n");
    }

    #[test]
    fn test_print_semicolon() {
        // Test PRINT with semicolon
        check_line_tokenisation("10 PRINT I\n");
        check_line_tokenisation("20 PRINT I;\n");
        check_line_tokenisation("30 PRINT \"test\";\n");
        check_line_tokenisation("40 PRINT A,B,C\n");
    }

    #[test]
    fn test_comment() {
        check_line_tokenisation("10 REM fldsfksjfksjkg");
        check_line_tokenisation("10 ' fldsfksjfksjkg");

        let _line = check_line_tokenisation("10 REM fldsfksjfksjkg:CALL\n");
    }

    #[test]
    fn test_locomotive_basic_examples() {
        // Examples extracted from Locomotive BASIC CPCWiki documentation

        // DATA/READ example - TODO: DATA needs special parsing for comma-separated values
        // check_line_tokenisation("10 DATA \"Hello, world!\", 42\n");
        // check_line_tokenisation("20 READ message$:PRINT message$\n");
        // check_line_tokenisation("30 READ answer:PRINT \"The answer is:\";answer\n");

        // FOR/NEXT example
        check_line_tokenisation("10 FOR I=1 TO 10\n");
        check_line_tokenisation("20 PRINT I;\n");
        check_line_tokenisation("30 NEXT I\n");
        check_line_tokenisation("40 PRINT I\n");

        // GOSUB/RETURN example
        check_line_tokenisation("10 PRINT \"Calling subroutine\"\n");
        check_line_tokenisation("20 GOSUB 100\n");
        check_line_tokenisation("30 PRINT \"Back from subroutine\"\n");
        check_line_tokenisation("40 END\n");
        check_line_tokenisation("100 REM Begin of the subroutine\n");
        check_line_tokenisation("110 PRINT \"Subroutine started\"\n");
        check_line_tokenisation("120 RETURN\n");

        // Simple GOTO example
        check_line_tokenisation("10 GOTO 100\n");
        check_line_tokenisation("20 REM not executed\n");
        check_line_tokenisation("30 REM not executed\n");
        check_line_tokenisation("100 PRINT \"Hello World!\"\n");

        // Endless loop example
        check_line_tokenisation("10 PRINT \"#\";\n");
        check_line_tokenisation("20 GOTO 10\n");

        // Conditional loop example
        check_line_tokenisation("10 I=1\n");
        check_line_tokenisation("20 PRINT I\n");
        check_line_tokenisation("30 I=I+1\n");
        check_line_tokenisation("40 IF I<25 THEN: GOTO 20\n");
        check_line_tokenisation("50 END\n");

        // INPUT example with IF
        check_line_tokenisation("10 INPUT \"guess a figure:\",f\n");
        check_line_tokenisation("20 IF f=10 THEN: PRINT \"right\": END\n");

        // MODE/INK example
        check_line_tokenisation("10 MODE 2\n");
        check_line_tokenisation("20 INK 0,3: REM Set background colour to red\n");
        check_line_tokenisation("30 INK 1,26: REM Set foreground/text colour to white\n");

        // LET example
        check_line_tokenisation("10 LET a$ = \"hello world\"\n");
        check_line_tokenisation("20 PRINT a$\n");

        // EOF/WHILE file reading example - TODO: NOT function not implemented
        check_line_tokenisation("10 OPENIN \"text.txt\"\n");
        // check_line_tokenisation("20 WHILE NOT EOF\n");
        check_line_tokenisation("30 LINE INPUT#9,a$\n");
        check_line_tokenisation("40 PRINT a$\n");
        check_line_tokenisation("50 WEND\n");
        check_line_tokenisation("60 CLOSEIN\n");

        // DEF FN example - TODO: DEF FN needs special parsing, decimals need float parser fix
        // check_line_tokenisation("10 gn=9.80665\n");
        // check_line_tokenisation("20 DEF FNgrv=s0+v0*t+0.5*gn*t^2\n");
        check_line_tokenisation("30 s0=0:v0=0:t=5\n");
        // check_line_tokenisation("40 PRINT \"...after\";t;\"seconds your dropped stone falls\";FNgrv;\"metres\"\n");

        // DRAW example
        check_line_tokenisation("10 CLG 2\n");
        check_line_tokenisation("20 DRAW 500,400,0\n");

        // MOVE/DRAWR example
        check_line_tokenisation("10 MOVE 200,200\n");
        check_line_tokenisation("20 DRAWR 100,100,0\n");

        // WINDOW/CURSOR example
        check_line_tokenisation("10 MODE 1:BORDER 0:LOCATE 8,2\n");
        check_line_tokenisation("20 PRINT \"use cursor up/down keys\"\n");
        check_line_tokenisation("30 WINDOW 39,39,1,25:CURSOR 1,1\n");

        // AUTO command - TODO: Immediate mode commands (no line number) not supported
        // check_line_tokenisation("AUTO 100,5\n");

        // DEFINT example - TODO: Range parsing (F,S or A-Z)
        // check_line_tokenisation("10 DEFINT F,S\n");
        check_line_tokenisation("20 FIRST=111.11:SECOND=22.2\n");
        check_line_tokenisation("30 PRINT FIRST,SECOND\n");

        // EVERY/AFTER example with interrupts - TODO: EVERY/AFTER not implemented
        check_line_tokenisation("10 REM > interrupts\n");
        // check_line_tokenisation("20 EVERY 50,0 GOSUB 100: REM > lowest priority\n");
        // check_line_tokenisation("30 EVERY 100,1 GOSUB 200\n");
        // check_line_tokenisation("40 EVERY 200,2 GOSUB 300\n");
        // check_line_tokenisation("50 AFTER 1000,3 GOSUB 400: REM > highest priority\n");
        check_line_tokenisation("60 WHILE flag=0\n");
        check_line_tokenisation("70 a=a+1:print a\n");
        check_line_tokenisation("80 WEND\n");
        check_line_tokenisation("90 END\n");
        check_line_tokenisation("100 REM #0\n");
        check_line_tokenisation("110 PEN 2:PRINT \"timer 0\":PEN 1\n");
        check_line_tokenisation("120 RETURN\n");
        check_line_tokenisation("200 REM #1\n");
        check_line_tokenisation("210 PEN 2:PRINT \"timer 1\":PEN 1\n");
        check_line_tokenisation("220 RETURN\n");
        check_line_tokenisation("300 REM #2\n");
        check_line_tokenisation("310 PEN 2:PRINT \"timer 2\":PEN 1\n");
        check_line_tokenisation("320 RETURN\n");
        check_line_tokenisation("400 REM #3\n");
        check_line_tokenisation("410 flag=1:PEN 2:PRINT \"no more interrupts...\"\n");
        check_line_tokenisation("420 RETURN\n");

        // Additional practical examples
        check_line_tokenisation("10 CLS\n");
        check_line_tokenisation("20 LOCATE 10,12\n");
        check_line_tokenisation("30 PRINT \"Press any key\"\n");

        check_line_tokenisation("10 FOR X=1 TO 100\n");
        check_line_tokenisation("20 FOR Y=1 TO 100\n");
        check_line_tokenisation("30 PLOT X,Y\n");
        check_line_tokenisation("40 NEXT Y\n");
        check_line_tokenisation("50 NEXT X\n");

        check_line_tokenisation("10 X=100:Y=200\n");
        check_line_tokenisation("20 MOVE X,Y\n");
        check_line_tokenisation("30 DRAW X+50,Y+50\n");
    }

    fn check_expression(code: &str) {
        let res = parse_numeric_expression(NumericExpressionConstraint::None).parse(code);
        match res {
            Ok(line) => {
                println!("{} => {:?}", code, &line);
            },
            Err(e) => {
                panic!("{:?}", e);
            }
        }
    }

    fn check_print_expression(code: &str) {
        let res = parse_print_expression.parse(code);
        match res {
            Ok(line) => {
                println!("{} => {:?}", code, &line);
            },
            Err(e) => {
                panic!("{:?}", e);
            }
        }
    }

    #[test]
    fn test_expression() {
        let exprs = ["ATN(1)", "ABS(-67.98)"];

        for exp in exprs.into_iter() {
            check_expression(exp);
            check_print_expression(exp);
        }
    }

    #[test]
    fn test_parse_numeric_expression() {
        let mut input = "x<0";
        let result =
            parse_numeric_expression(NumericExpressionConstraint::None).parse_next(&mut input);
        println!("Result: {:?}", result);
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_general_expression() {
        let mut input = "x<0";
        let result = parse_general_expression(&mut input);
        println!("Result: {:?}", result);
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_graphics_pen() {
        // Test just the instruction parser first
        let mut input_instr = "GRAPHICS PEN c\n";
        let result_instr = parse_graphics_pen(&mut input_instr);
        println!("parse_graphics_pen instruction: {:?}", result_instr);
        println!("Remaining input: '{}'", input_instr);
        assert!(
            result_instr.is_ok(),
            "GRAPHICS PEN c instruction should parse"
        );

        // Test via parse_instruction
        let mut input2 = "GRAPHICS PEN 1\n";
        let result2 = parse_instruction(&mut input2);
        println!("parse_instruction with GRAPHICS PEN 1: {:?}", result2);
        assert!(
            result2.is_ok(),
            "GRAPHICS PEN 1 via parse_instruction should parse"
        );

        // Test via parse_instruction with variable
        let mut input3 = "GRAPHICS PEN c\n";
        let result3 = parse_instruction(&mut input3);
        println!("parse_instruction with GRAPHICS PEN c: {:?}", result3);
        assert!(
            result3.is_ok(),
            "GRAPHICS PEN c via parse_instruction should parse"
        );

        // Test full line
        let mut input = "70 GRAPHICS PEN c\n";
        let result = parse_basic_line.parse(input);
        println!("parse_basic_line result: {:?}", result);
        assert!(result.is_ok(), "70 GRAPHICS PEN c should parse");
    }

    #[test]
    fn test_parse_if() {
        // Test numeric expression with unary minus
        let mut input_unary = "-dx";
        let result_unary = parse_numeric_expression(NumericExpressionConstraint::None)
            .parse_next(&mut input_unary);
        println!("parse_numeric_expression on '-dx': {:?}", result_unary);

        // Test assignment first
        let mut input_assign = "dx=-dx";
        let result_assign = parse_assign(&mut input_assign);
        println!("parse_assign result: {:?}", result_assign);

        let mut input = "IF x<0 THEN dx=-dx";
        let result = parse_if(&mut input);
        println!("parse_if result: {:?}", result);
        assert!(result.is_ok());

        // Test instruction parsing (without line number)
        let mut input2 = "IF x<0 THEN dx=-dx\n";
        let result2 = parse_instruction(&mut input2);
        println!("parse_instruction on full IF result: {:?}", result2);
        println!("Remaining input after IF: '{}'", input2);

        // Also test parsing just the assignment part
        let mut input3 = "dx=-dx\n";
        let result3 = parse_instruction(&mut input3);
        println!("parse_instruction on 'dx=-dx' result: {:?}", result3);

        // Test the specific sequence: IF THEN assignment
        let mut input4 = "IF x<0 THEN dx=-dx\n";
        let r1 = parse_instruction(&mut input4);
        println!("\n1st instruction: {:?}", r1);
        println!("After 1st, input: '{}'", input4);

        if !input4.is_empty() && !input4.starts_with('\n') && !input4.starts_with(':') {
            // Should be able to parse second instruction
            let r2 = parse_instruction(&mut input4);
            println!("2nd instruction: {:?}", r2);
            println!("After 2nd, input: '{}'", input4);
        }

        // Test full line parsing
        // TODO: IF...THEN statement (without colon) not yet supported
        // let line1 = parse_basic_line.parse("100 IF x<0 THEN dx=-dx\n");
        // With colon it should work:
        let line1 = parse_basic_line.parse("100 IF x<0 THEN: dx=-dx\n");
        match line1 {
            Ok(l) => {
                println!("Parsed full line: {:?}", l);
            },
            Err(e) => {
                panic!("Failed to parse full line: {:?}", e);
            }
        }
    }

    #[test]
    fn test_parse_while() {
        // Test WHILE with string comparison
        let mut input = "WHILE INKEY$=\"\"";
        let result = parse_while(&mut input);
        println!("parse_while result: {:?}", result);
        assert!(result.is_ok(), "parse_while should handle INKEY$=\"\"");

        // Test full line
        let line = parse_basic_line.parse("80 WHILE INKEY$=\"\"\n");
        match line {
            Ok(l) => {
                println!("Parsed WHILE line: {:?}", l);
            },
            Err(e) => {
                panic!("Failed to parse WHILE line: {:?}", e);
            }
        }

        // Test compound condition with AND
        println!("\n--- Testing compound WHILE condition ---");
        let line2 = parse_basic_line.parse("80 WHILE r<300 AND INKEY$=\"\"\n");
        match line2 {
            Ok(l) => {
                println!("Parsed compound WHILE line: {:?}", l);
            },
            Err(e) => {
                panic!("Failed to parse compound WHILE: {:?}", e);
            }
        }
    }

    #[test]
    fn test_amstrad_cpc_projects() {
        // Test bounce.bas
        check_line_tokenisation("10 MODE 1\n");
        check_line_tokenisation("20 BORDER 0\n");
        check_line_tokenisation("30 INK 0,0:INK 1,26:INK 2,6:INK 3,18\n");
        check_line_tokenisation("70 GRAPHICS PEN 1\n");

        // Debug: Test simple IF first
        // TODO: IF...THEN statement (without colon) is not yet supported - needs parser refactoring
        // check_line_tokenisation("100 IF x<0 THEN dx=-dx\n");
        check_line_tokenisation("100 IF x<0 THEN: dx=-dx\n"); // Workaround: use colon

        check_line_tokenisation("80 WHILE INKEY$=\"\"\n");
        // TODO: Same issue with THEN without colon
        // check_line_tokenisation("120 IF x<0 OR x>639 THEN dx=-dx\n");
        check_line_tokenisation("120 IF x<0 OR x>639 THEN: dx=-dx\n"); // Workaround
        check_line_tokenisation("160 CALL &BB18\n");

        // Test plasma.bas
        check_line_tokenisation("40 FOR x=0 TO 639 STEP 4\n");
        check_line_tokenisation("60 c=INT(2+2*SIN(x/40)+2*COS(y/30)) AND 3\n");

        // Test sectfgt.bas
        check_line_tokenisation("10 ' Sector Fight\n");
        check_line_tokenisation("20 RANDOMIZE TIME\n");
        // TODO: CLEAR INPUT not yet implemented
        // check_line_tokenisation("70 CLEAR INPUT:LOCATE 1,1:PRINT \"Select mode (0-Mode0 1-Mode1)\";\n");
        // TODO: THEN without colon
        // check_line_tokenisation("130 IF UPPER$(a$)=\"Y\" THEN ps=1 ELSE ps=0\n");
        // TODO: DIM with 3 dimensions may have issue
        // check_line_tokenisation("320 DIM st(2,ial,1):DIM st$(ial):RESTORE 3500:FOR i=0 TO ial:READ st$(i):NEXT\n");
        // TODO: THEN without colon (multiple on one line)
        // check_line_tokenisation("570 r=RND:IF r<pnprb(pnrm) THEN pn1=pnrm ELSE IF r<pnprb(patt) THEN pn1=patt ELSE IF r<pnprb(prnd) THEN pn1=prnd ELSE pn1=pdef\n");
        // check_line_tokenisation("650 IF h=0 THEN id1$=\"CPU 1\":id2$=\"CPU 2\" ELSE id1$=\"CPU\":id2$=\"You\"\n");
    }

    #[test]
    fn test_inline_comment() {
        check_line_tokenisation("10 x=5' this is a comment\n");
        check_line_tokenisation("20 PRINT \"hello\"' comment\n");
        check_line_tokenisation("30 a=1:b=2' comment\n");
        check_line_tokenisation("40 a=1:' just comment\n");
        check_line_tokenisation("50 IF x=1 THEN y=2:' comment\n");
        check_line_tokenisation("60 IF x=1 THEN a=1:b=2:c=3:' comment\n");
        check_line_tokenisation("71 GOSUB 100:' comment\n");
        check_line_tokenisation("72 SOUND 1,200,20,15:' comment\n");
        check_line_tokenisation("73 GOSUB 100:GOSUB 200:' comment\n");
        check_line_tokenisation("74 GOSUB 100:SOUND 1,200,20,15:' comment\n");
    }

    #[test]
    fn test_paper_pen() {
        check_line_tokenisation("10 PAPER 0\n");
        check_line_tokenisation("20 PEN 1\n");
        check_line_tokenisation("30 PAPER 0:PEN 1\n");
        check_line_tokenisation("40 NEXT:PAPER cpuclr:PEN ctx\n");
        // Test the problematic pattern from line 122
        check_line_tokenisation("50 IF ps=1 THEN FOR i=1 TO 10:NEXT:PAPER 0:PEN 1\n");
    }

    #[test]
    fn test_line_122_components() {
        // Test each component individually
        check_line_tokenisation("10 IF ps=1 THEN a$=\"\"\n");
        check_line_tokenisation("15 a$=COPYCHR$(#0)\n");
        check_line_tokenisation("16 LOCATE i,sy\n");
        check_line_tokenisation("17 a$=a$+COPYCHR$(#0)\n");
        check_line_tokenisation("20 LOCATE i,sy:a$=a$+COPYCHR$(#0)\n");
        check_line_tokenisation("30 FOR i=sx TO cols:LOCATE i,sy:a$=a$+COPYCHR$(#0):NEXT\n");
        check_line_tokenisation("40 PAPER cpuclr\n");
        check_line_tokenisation("50 PEN ctx\n");
        check_line_tokenisation("60 LOCATE sx,sy\n");
        check_line_tokenisation("70 PRINT a$\n");
        check_line_tokenisation("80 PAPER cbg\n");
        check_line_tokenisation("90 PEN cpuclr\n");
        check_line_tokenisation("100 CLEAR INPUT\n");
        check_line_tokenisation("110 CALL &BB18\n");

        // Test combinations
        check_line_tokenisation("120 IF ps=1 THEN a$=\"\":FOR i=sx TO cols:NEXT\n");
        check_line_tokenisation("130 IF ps=1 THEN a$=\"\":FOR i=sx TO cols:NEXT:PAPER cpuclr\n");
        check_line_tokenisation("140 FOR i=1 TO 10:NEXT:PAPER cpuclr\n");
        check_line_tokenisation("150 FOR i=1 TO 10:NEXT:PAPER cpuclr:PEN ctx\n");

        // Test exact line 122
        check_line_tokenisation(
            "1220 IF ps=1 THEN a$=\"\":FOR i=sx TO cols:LOCATE i,sy:a$=a$+COPYCHR$(#0):NEXT:PAPER cpuclr:PEN ctx:LOCATE sx,sy:PRINT a$:PAPER cbg:PEN cpuclr:CLEAR INPUT:CALL &BB18\n"
        );
    }

    /// Helper function to test round-trip: parse then reconstruct source code
    fn check_roundtrip(code: &str) {
        let original = code.trim_end(); // Remove trailing newline for comparison
        let parsed = parse_basic_line.parse(code);
        match parsed {
            Ok(line) => {
                let reconstructed = line.to_string();
                assert_eq!(
                    original, reconstructed,
                    "\nOriginal:      {}\nReconstructed: {}\n",
                    original, reconstructed
                );
            },
            Err(e) => {
                panic!("Failed to parse: {:?}", e);
            }
        }
    }

    #[test]
    fn test_copychr_roundtrip() {
        // Test COPYCHR$ with different stream numbers
        check_roundtrip("10 a$=COPYCHR$(#0)\n");
        check_roundtrip("20 a$=COPYCHR$(#1)\n");
        check_roundtrip("30 a$=COPYCHR$(#9)\n");

        // Test in context
        check_roundtrip("40 LOCATE 1,2:a$=COPYCHR$(#0)\n");
        check_roundtrip("50 FOR i=1 TO 10:a$=a$+COPYCHR$(#0):NEXT\n");
    }

    #[test]
    fn test_numeric_roundtrip() {
        // Test numeric expressions and functions
        check_roundtrip("10 x=0\n");
        check_roundtrip("20 x=10\n");
        check_roundtrip("30 x=x+1\n");
        check_roundtrip("40 LOCATE 1,2\n");
        check_roundtrip("50 FOR i=1 TO 10:NEXT\n");
        check_roundtrip("60 PAPER 0:PEN 1\n");
    }

    // Note: Full string literal reconstruction requires handling ValueQuotedString tokens
    // which contain embedded string data. This is a known limitation of the current Display implementation.
    #[test]
    #[ignore]
    fn test_string_functions_roundtrip() {
        // Test all string functions
        check_roundtrip("10 a$=CHR$(65)\n");
        check_roundtrip("20 a$=LEFT$(b$,5)\n");
        check_roundtrip("30 a$=RIGHT$(b$,3)\n");
        check_roundtrip("40 a$=MID$(b$,2,4)\n");
        check_roundtrip("50 a$=MID$(b$,2)\n");
        check_roundtrip("60 a$=SPACE$(10)\n");
        check_roundtrip("70 a$=STR$(123)\n");
        check_roundtrip("80 a$=LOWER$(b$)\n");
        check_roundtrip("90 a$=UPPER$(b$)\n");
        check_roundtrip("100 a$=BIN$(255)\n");
        check_roundtrip("110 a$=DEC$(123)\n");
        check_roundtrip("120 a$=HEX$(255)\n");
        check_roundtrip("121 a$=HEX$(255,4)\n");
        check_roundtrip("130 a$=STRING$(5,\"*\")\n");
        check_roundtrip("140 a$=INKEY$(50)\n");
    }

    #[test]
    #[ignore]
    fn test_stream_syntax_roundtrip() {
        // Test various commands with #stream syntax
        check_roundtrip("10 PRINT #1,\"hello\"\n");
        check_roundtrip("20 PEN #2,3\n");
        check_roundtrip("30 PAPER #3,4\n");
        check_roundtrip("40 CLS #0\n");
        check_roundtrip("50 LOCATE #1,5,10\n");
        check_roundtrip("60 TAG #2\n");
        check_roundtrip("70 TAGOFF #3\n");
        check_roundtrip("80 WINDOW #0,1,40,1,25\n");
        check_roundtrip("90 LINE INPUT #4,a$\n");
        check_roundtrip("100 WRITE #5,x,y\n");
    }

    #[test]
    #[ignore]
    fn test_complex_line_roundtrip() {
        // Test the complex line 122 from sectfgt.bas
        check_roundtrip(
            "1220 IF ps=1 THEN a$=\"\":FOR i=sx TO cols:LOCATE i,sy:a$=a$+COPYCHR$(#0):NEXT:PAPER cpuclr:PEN ctx:LOCATE sx,sy:PRINT a$:PAPER cbg:PEN cpuclr:CLEAR INPUT:CALL &BB18\n"
        );
    }

    // A variable reference used to fall through to one raw-ASCII
    // `SimpleToken` per character (no wrapping marker, no bit-7
    // terminator), which is not the real CPC wire format and made a real
    // CPC report "Syntax error" while LISTing/RUNning almost any line with
    // a variable in it - see tokens.rs's `variable_as_bytes_*` tests for
    // the format itself. These lock in the *parsing* side: a bare
    // identifier must become exactly one `BasicToken::Variable`, not N
    // `SimpleToken`s.
    #[test]
    fn a_bare_variable_reference_is_one_variable_token_not_one_per_character() {
        let line = check_line_tokenisation("10 theta=1\n");
        let lhs = &line.tokens()[0];
        match lhs {
            BasicToken::Variable(kind, name, _offset) => {
                assert_eq!(name, "theta");
                assert_eq!(*kind, BasicTokenNoPrefix::VariableDefinition3);
            },
            other => panic!("expected a single Variable token, got {other:?}")
        }
    }

    #[test]
    fn a_string_variable_reference_uses_the_string_kind_with_no_sigil_in_the_name() {
        let line = check_line_tokenisation("10 a$=\"hi\"\n");
        match &line.tokens()[0] {
            BasicToken::Variable(kind, name, _offset) => {
                assert_eq!(name, "a");
                assert_eq!(*kind, BasicTokenNoPrefix::StringVariableDefinition);
            },
            other => panic!("expected a single Variable token, got {other:?}")
        }
    }

    #[test]
    fn an_integer_variable_reference_uses_the_integer_kind_with_no_sigil_in_the_name() {
        let line = check_line_tokenisation("10 i%=1\n");
        match &line.tokens()[0] {
            BasicToken::Variable(kind, name, _offset) => {
                assert_eq!(name, "i");
                assert_eq!(*kind, BasicTokenNoPrefix::IntegerVariableDefinition);
            },
            other => panic!("expected a single Variable token, got {other:?}")
        }
    }

    // Regression test for the exact reported bug: real cpclib-basic output
    // for pendulum.bas's line 20 (`20 theta=pi/2`), captured from a real
    // emulator's RAM after our own fix, must match this wire format -
    // marker &0d, offset &0000 (fresh, not yet runtime-resolved), then
    // "theta" with bit 7 set on the last character.
    #[test]
    fn pendulum_bas_theta_assignment_encodes_to_the_real_wire_format() {
        let prog = BasicProgram::parse("20 theta=pi/2\n").unwrap();
        let bytes = prog.as_bytes();

        // length(2) + line number(2) + THETA reference(8) + ...
        assert_eq!(
            &bytes[4..12],
            &[0x0D, 0x00, 0x00, b't', b'h', b'e', b't', b'a' | 0x80]
        );
    }

    #[test]
    fn a_program_with_repeated_variable_references_decodes_back_with_the_same_name() {
        let prog = BasicProgram::parse("10 theta=1\n20 theta=theta+1\n").unwrap();
        let bytes = prog.as_bytes();

        let decoded = BasicProgram::decode(&bytes).expect(
            "a program whose variable references carry the real wire format \
             (marker + offset + bit-7-terminated name) must decode cleanly"
        );

        let names: Vec<&str> = decoded
            .lines()
            .iter()
            .flat_map(|l| l.tokens())
            .filter_map(|t| {
                match t {
                    BasicToken::Variable(_, name, _) => Some(name.as_str()),
                    _ => None
                }
            })
            .collect();

        assert_eq!(names, vec!["theta", "theta", "theta"]);
    }
}

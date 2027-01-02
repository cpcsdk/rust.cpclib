//! How long some assembly lasts

use std::collections::HashSet;

use cpclib_asm::TokenExt;
use cpclib_asm::parser::obtained::{LocatedToken, LocatedTokenInner};
use cpclib_asm::parser::parse_z80_str;
use cpclib_tokens::{ExprElement, ListingElement, Mnemonic};
use cpclib_z80flow::cost::opcode_duration;
use cpclib_z80flow::{InstructionCost, cost_range};

/// What is repeated is written as many times as it runs
fn flatten<'a>(tokens: &'a [LocatedToken], all: &mut Vec<&'a LocatedToken>) -> Result<(), String> {
    for token in tokens {
        if all.len() > 100_000 {
            return Err("this assembly is too long".into());
        }
        if token.is_repeat() {
            let count = token.repeat_count();
            if !count.is_value() {
                return Err("the count of a `repeat` must be a number".into());
            }
            for _ in 0..count.value() {
                flatten(token.repeat_listing(), all)?;
            }
        }
        else {
            all.push(token);
        }
    }
    Ok(())
}

/// How long an instruction lasts
fn cost(token: &LocatedToken) -> InstructionCost {
    use InstructionCost::*;
    if token.is_comment() || token.is_label() {
        return Fixed(0);
    }
    if let LocatedTokenInner::WaitNops(count) = &**token {
        return if count.is_value() {
            Fixed(count.value() as u32)
        }
        else {
            Unknown
        };
    }
    let Some(mnemonic) = token.mnemonic()
    else {
        // some bytes that are instructions
        let is_data =
            token.is_db() || token.is_dw() || matches!(&**token, LocatedTokenInner::Defs(_));
        let duration = is_data.then(|| token.to_token().estimated_duration());
        return match duration {
            Some(Ok(nops)) => Fixed(nops as u32),
            _ => Unknown
        };
    };
    let (arg1, arg2) = (token.mnemonic_arg1(), token.mnemonic_arg2());
    let conditional = |taken, not_taken| {
        if arg1.is_some() {
            Conditional { taken, not_taken }
        }
        else {
            Fixed(taken)
        }
    };
    match mnemonic {
        Mnemonic::Jr => conditional(3, 2),
        Mnemonic::Jp if arg1.is_some() => conditional(3, 3),
        Mnemonic::Djnz => {
            Conditional {
                taken: 4,
                not_taken: 3
            }
        },
        Mnemonic::Ret if arg1.is_some() => conditional(4, 2),
        _ => opcode_duration(mnemonic, arg1, arg2).map_or(Unknown, Fixed)
    }
}

/// Whether its effect on the time cannot be known from its line alone
fn changes_path(mnemonic: &Mnemonic) -> bool {
    matches!(
        mnemonic,
        Mnemonic::Ret | Mnemonic::Jr | Mnemonic::Jp | Mnemonic::Djnz
    ) || is_never_measured(mnemonic)
}

fn is_never_measured(mnemonic: &Mnemonic) -> bool {
    matches!(
        mnemonic,
        Mnemonic::Call
            | Mnemonic::Rst
            | Mnemonic::Halt
            | Mnemonic::Reti
            | Mnemonic::Retn
            | Mnemonic::Ldir
            | Mnemonic::Lddr
            | Mnemonic::Cpir
            | Mnemonic::Cpdr
            | Mnemonic::Inir
            | Mnemonic::Indr
            | Mnemonic::Otir
            | Mnemonic::Otdr
    )
}

/// BASM verifies `__nops` by adding the durations of the lines up to `.end`, which is wrong with
/// a loop or a call. Without `.end`, such a routine is trusted: this tells whether it is the case.
/// `sources` are the assembly files.
pub(crate) fn is_trusted(name: &str, sources: &[String]) -> Result<bool, String> {
    for source in sources {
        // BASM will explain what it does not understand
        let Ok(listing) = parse_z80_str(source)
        else {
            continue;
        };
        let mut tokens = Vec::new();
        if flatten(&listing, &mut tokens).is_err() {
            continue;
        }
        let is_label = |t: &LocatedToken, name: &str| {
            t.is_label() && t.label_symbol().to_string().trim_end_matches(':') == name
        };
        let Some(start) = tokens.iter().position(|t| is_label(t, name))
        else {
            continue;
        };
        let full = format!("{name}.end");
        let mut jump = None;
        for token in &tokens[start + 1..] {
            if is_label(token, ".end") || is_label(token, &full) {
                return match jump {
                    Some(jump) => {
                        Err(format!(
                            "the duration of `{name}` cannot be verified up to its `.end`, because \
                             of `{jump}`: count all its turns yourself in `__nops`, and remove \
                             `.end` to be trusted"
                        ))
                    },
                    None => Ok(false)
                };
            }
            // another routine
            if token.is_label() && !token.label_symbol().starts_with('.') {
                break;
            }
            let text = token.to_string().trim().to_owned();
            // the end, or BASM will say that it is not at `.end`
            let is_ret = text.eq_ignore_ascii_case("ret");
            if jump.is_none() && !is_ret && token.mnemonic().is_some_and(changes_path) {
                jump = Some(text);
            }
        }
        // without any jump, BASM will ask for `.end`
        return Ok(jump.is_some());
    }
    Ok(false)
}

/// How many nops some assembly lasts, when it is always the same. A routine ends with `ret`,
/// and the rest with its last line.
pub(crate) fn duration_of(text: &str, is_routine: bool) -> Result<u32, String> {
    let listing =
        parse_z80_str(text).map_err(|_| "BASM does not understand this assembly".to_owned())?;
    let mut tokens = Vec::new();
    flatten(&listing, &mut tokens)?;
    let labels: HashSet<String> = tokens
        .iter()
        .filter(|t| t.is_label())
        .map(|t| t.label_symbol().to_string())
        .collect();
    for token in &tokens {
        let refused = match token.mnemonic() {
            Some(Mnemonic::Ret) => !is_routine,
            Some(Mnemonic::Jr | Mnemonic::Jp | Mnemonic::Djnz) => {
                let target = token.mnemonic_arg2().or(token.mnemonic_arg1());
                !target.is_some_and(|target| labels.contains(&target.to_string()))
            },
            Some(mnemonic) if is_never_measured(mnemonic) => true,
            _ => matches!(cost(token), InstructionCost::Unknown)
        };
        if refused {
            return Err(format!(
                "`{}` is not measured: put it in a routine with `__nops`",
                token.to_string().trim()
            ));
        }
    }
    let range = cost_range(&tokens, cost)?;
    if range.unbounded {
        return Err("there is a loop in this assembly: put it in a routine with `__nops`".into());
    }
    if range.min != range.max {
        return Err(format!(
            "this assembly lasts from {} to {} nops",
            range.min, range.max
        ));
    }
    Ok(range.min)
}

#[cfg(test)]
mod tests {
    use super::{duration_of, is_trusted};

    #[test]
    fn what_basm_cannot_verify() {
        let check = |text: &str| is_trusted("w", &["v: ret".to_owned(), text.to_owned()]);
        assert_eq!(check("w: nop\n.end ret\n"), Ok(false));
        assert_eq!(check("w: nop\n ret\n"), Ok(false));
        assert_eq!(check("w: ld b,9\n.l djnz .l\n ret\nx: nop\n"), Ok(true));
        for body in ["ld b,9\n.l djnz .l", "call x", "ldir", "ret z"] {
            for end in [".end", "w.end"] {
                let result = check(&format!("w: nop\n {body}\n{end} ret\n"));
                assert!(result.is_err(), "{body}: {result:?}");
            }
        }
        // the one of somebody else
        assert_eq!(check("w: nop\n ret\nx: call w\n.end ret\n"), Ok(false));
    }

    #[test]
    fn durations_of_assembly() {
        for (text, nops) in [
            (" ld bc,#7f10 : out (c),c : ld c,a : out (c),c", 12),
            (" jr z,.here : nop : .here", 3),
            (" repeat 10 : inc hl : rend", 20),
            (" defs 5 : waitnops 7 : push ix : pop ix", 21)
        ] {
            assert_eq!(duration_of(text, false), Ok(nops), "{text}");
        }
        for text in [
            " ret",
            " call x",
            " jp x",
            " jp (hl)",
            " halt",
            " ldir",
            " jr z,.here : inc hl : .here",
            ".again djnz .again",
            " djnz $",
            " unknown 1"
        ] {
            assert!(duration_of(text, false).is_err(), "{text}");
        }
        assert_eq!(duration_of("x: di\n ret\n", true), Ok(4));
    }
}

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
            Some(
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
            ) => true,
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
    use super::duration_of;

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

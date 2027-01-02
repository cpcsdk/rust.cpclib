//! `__exact`, `__wait`, and the C functions that are `__nops`: how long the instructions
//! last is known once nothing else changes them.
//!
//! The instructions are followed from the beginning to the end, with what is known of the
//! registers and of the private variables, so the loops that count from a constant are really
//! counted. When a condition is not known, its two sides are followed up to where they meet,
//! and the shortest one waits. What is left is waited for at the end.

use std::collections::HashMap;

use cpclib_c_front::ir::{Label, Timer};

use crate::machine::*;
use crate::optimise::{effects, labels};

/// Instructions followed before we give up
const MAX_STEPS: usize = 3_000_000;
/// Nops counted before we give up: a minute. What is added to it remains far from an overflow.
const MAX_TIME: u32 = 60_000_000;
/// Waits that can be added to the sides of the conditions
const MAX_CHANGES: usize = 500;
/// The duration of `ret`
const RET: u32 = 3;

/// How long what is not in the function lasts
pub(crate) trait Durations {
    /// A call, without the instruction `call`, but with `ret`
    fn call(&self, target: &str) -> Result<u32, String>;
    /// Some assembly of the user
    fn assembly(&self, text: &str) -> Result<u32, String>;
}

/// Why something cannot be measured
enum Failure {
    /// The two sides of the condition at this place: what the one that jumps has to wait, or
    /// the other one when it is negative
    Unequal(usize, i64),
    /// The place, and the reason
    Unknown(usize, String)
}

type Measured<T> = Result<T, Failure>;

/// Where a measure stops
#[derive(Clone, Copy)]
enum Part {
    /// At the end of the timer
    Block(Label),
    /// There too, and where a turn begins
    Turn(Label),
    /// When the function returns
    Function
}

type Byte = Option<u8>;

/// What is known. What is not there is unknown.
#[derive(Clone, Default, PartialEq)]
struct State {
    regs: [Byte; 7],
    /// The halves of IX and IY
    halves: [Byte; 4],
    variables: HashMap<(usize, u8), u8>,
    zero: Option<bool>,
    carry: Option<bool>,
    stack: Vec<[Byte; 2]>
}

impl State {
    /// What is true on both sides
    fn merge(&mut self, other: &Self) {
        let mine = self.regs.iter_mut().chain(&mut self.halves);
        for (a, b) in mine.zip(other.regs.into_iter().chain(other.halves)) {
            *a = a.filter(|a| Some(*a) == b);
        }
        self.variables
            .retain(|name, value| other.variables.get(name) == Some(value));
        self.zero = self.zero.filter(|z| Some(*z) == other.zero);
        self.carry = self.carry.filter(|c| Some(*c) == other.carry);
        if self.stack.len() != other.stack.len() {
            self.stack.clear();
        }
        for (a, b) in self.stack.iter_mut().zip(&other.stack) {
            if a != b {
                *a = [None; 2];
            }
        }
    }

    fn forget(&mut self, regs: Regs) {
        for (i, reg) in self.regs.iter_mut().enumerate() {
            if regs & (1 << i) != 0 {
                *reg = None;
            }
        }
        for half in (0..Half::COUNT).map(Half) {
            if regs & half.bits() != 0 {
                self.halves[half.0 as usize] = None;
            }
        }
        if regs & FZ != 0 {
            self.zero = None;
        }
        if regs & FC != 0 {
            self.carry = None;
        }
    }

    fn set(&mut self, to: &Arg, value: Byte) {
        match to {
            Arg::R(r) => self.regs[r.index()] = value,
            Arg::X(half) => self.halves[half.0 as usize] = value,
            Arg::Var(var, byte) => self.set_variable(*var, *byte, value),
            _ => {}
        }
    }

    fn set_variable(&mut self, var: usize, byte: u8, value: Byte) {
        match value {
            Some(value) => {
                self.variables.insert((var, byte), value);
            },
            None => {
                self.variables.remove(&(var, byte));
            }
        }
    }

    fn byte(&self, from: &Arg) -> Byte {
        match from {
            Arg::R(r) => self.regs[r.index()],
            Arg::X(half) => self.halves[half.0 as usize],
            Arg::Var(var, byte) => self.variables.get(&(*var, *byte)).copied(),
            Arg::Imm(_) => word_of(from).map(|w| w as u8),
            _ => None
        }
    }

    /// The low byte, then the high one
    fn bytes(&self, from: &Arg) -> [Byte; 2] {
        match from {
            Arg::P(p) if p.has_halves() => [p.low(), p.high()].map(|r| self.regs[r.index()]),
            Arg::Var(var, _) => [0, 1].map(|byte| self.byte(&Arg::Var(*var, byte))),
            Arg::Imm(_) => {
                match word_of(from) {
                    Some(w) => w.to_le_bytes().map(Some),
                    None => [None; 2]
                }
            },
            _ => [None; 2]
        }
    }

    fn set_bytes(&mut self, to: &Arg, value: [Byte; 2]) {
        match to {
            Arg::P(p) if p.has_halves() => {
                self.regs[p.low().index()] = value[0];
                self.regs[p.high().index()] = value[1];
            },
            Arg::Var(var, _) => {
                self.set_variable(*var, 0, value[0]);
                self.set_variable(*var, 1, value[1]);
            },
            _ => {}
        }
    }

    fn word(&self, from: &Arg) -> Option<u16> {
        let [low, high] = self.bytes(from);
        Some(u16::from_le_bytes([low?, high?]))
    }

    /// Whether a condition is true
    fn test(&self, condition: &str) -> Option<bool> {
        match condition {
            "z" => self.zero,
            "nz" => self.zero.map(|z| !z),
            "c" => self.carry,
            "nc" => self.carry.map(|c| !c),
            _ => None
        }
    }

    /// A computation on A. What it gives, and the carry.
    fn compute(&self, op: &str, other: &Arg) -> Option<(u8, bool)> {
        let itself = *other == Arg::R(R8::A);
        match op {
            "xor" | "sub" if itself => return Some((0, false)),
            "sbc" if itself => {
                let carry = self.carry?;
                return Some((0u8.wrapping_sub(carry as u8), carry));
            },
            _ => {}
        }
        let (a, b) = (self.regs[0], self.byte(other));
        if op == "and" && (a == Some(0) || b == Some(0)) {
            return Some((0, false));
        }
        let (a, b) = (a?, b?);
        let with_carry = |carry: bool, value: i32| (value as u8, carry);
        Some(match op {
            "and" => (a & b, false),
            "or" => (a | b, false),
            "xor" => (a ^ b, false),
            "add" | "adc" => {
                let sum = a as i32 + b as i32 + (op == "adc" && self.carry?) as i32;
                with_carry(sum > 0xFF, sum)
            },
            _ => {
                let rest = a as i32 - b as i32 - (op == "sbc" && self.carry?) as i32;
                with_carry(rest < 0, rest)
            }
        })
    }

    /// Anything else than a jump
    fn execute(&mut self, op: &Insn) {
        let before = self.clone();
        // whatever is not understood below
        self.forget(op.effects().1);
        let args = op.args.as_slice();
        if args.iter().any(|a| matches!(a, Arg::X(_))) {
            // the other half stays
            self.halves = before.halves;
        }
        match (op.op, args) {
            (
                "ld",
                [
                    to @ (Arg::R(_) | Arg::X(_) | Arg::Var(..)),
                    from @ Arg::R(_)
                ]
            ) => {
                self.set(to, before.byte(from));
            },
            ("ld", [to @ (Arg::R(_) | Arg::X(_)), from]) => self.set(to, before.byte(from)),
            ("ld", [to @ (Arg::P(_) | Arg::Var(..)), from]) => {
                let is_word = args.iter().any(|a| matches!(a, Arg::P(_)));
                if is_word {
                    self.set_bytes(to, before.bytes(from));
                }
                else {
                    self.set(to, before.byte(from));
                }
            },
            ("inc" | "dec", [pair @ Arg::P(_)]) => {
                let step = if op.op == "inc" { 1 } else { 0xFFFF };
                let value = before.word(pair).map(|w| w.wrapping_add(step));
                self.set_bytes(pair, split(value));
            },
            ("inc" | "dec", [at]) => {
                let step = if op.op == "inc" { 1 } else { 0xFF };
                let value = before.byte(at).map(|b| b.wrapping_add(step));
                self.set(at, value);
                self.zero = value.map(|v| v == 0);
            },
            ("add" | "adc" | "sbc", [to @ Arg::P(Pair::HL), other]) => {
                let (a, b) = (before.word(to), before.word(other));
                let carry = match op.op {
                    "add" => Some(0),
                    _ => before.carry.map(i32::from)
                };
                let (mut value, mut out) = (None, None);
                if let (Some(a), Some(b), Some(carry)) = (a, b, carry) {
                    let result = match op.op {
                        "sbc" => a as i32 - b as i32 - carry,
                        _ => a as i32 + b as i32 + carry
                    };
                    value = Some(result as u16);
                    out = Some(!(0..=0xFFFF).contains(&result));
                }
                self.set_bytes(to, split(value));
                self.carry = out;
                if op.op != "add" {
                    self.zero = value.map(|v| v == 0);
                }
            },
            ("add" | "adc" | "sub" | "sbc" | "and" | "or" | "xor" | "cp", [.., other]) => {
                let result = before.compute(op.op, other);
                if op.op != "cp" {
                    self.regs[0] = result.map(|(value, _)| value);
                }
                self.zero = result.map(|(value, _)| value == 0);
                self.carry = match op.op {
                    "and" | "or" | "xor" => Some(false),
                    _ => result.map(|(_, carry)| carry)
                };
            },
            ("cpl", _) => self.regs[0] = before.regs[0].map(|a| !a),
            ("neg", _) => {
                self.regs[0] = before.regs[0].map(u8::wrapping_neg);
                self.zero = before.regs[0].map(|a| a == 0);
                self.carry = before.regs[0].map(|a| a != 0);
            },
            ("sla" | "sra" | "srl" | "rl" | "rr", [at]) => {
                let result = before.byte(at).and_then(|v| {
                    Some(match op.op {
                        "sla" => (v << 1, v & 0x80 != 0),
                        "sra" => (((v as i8) >> 1) as u8, v & 1 != 0),
                        "srl" => (v >> 1, v & 1 != 0),
                        "rl" => (v << 1 | before.carry? as u8, v & 0x80 != 0),
                        _ => (v >> 1 | (before.carry? as u8) << 7, v & 1 != 0)
                    })
                });
                self.set(at, result.map(|(value, _)| value));
                self.zero = result.map(|(value, _)| value == 0);
                self.carry = result.map(|(_, carry)| carry);
            },
            ("ex", [Arg::P(a), Arg::P(b)]) => {
                self.set_bytes(&args[0], before.bytes(&Arg::P(*b)));
                self.set_bytes(&args[1], before.bytes(&Arg::P(*a)));
            },
            ("push", [pair]) => self.stack.push(before.bytes(pair)),
            ("pop", [pair]) => {
                let value = self.stack.pop().unwrap_or_default();
                self.set_bytes(pair, value);
            },
            _ => {}
        }
    }
}

fn split(word: Option<u16>) -> [Byte; 2] {
    word.map_or([None; 2], |w| w.to_le_bytes().map(Some))
}

fn word_of(arg: &Arg) -> Option<u16> {
    let Arg::Imm(text) = arg
    else {
        return None;
    };
    text.parse::<i32>()
        .ok()
        .filter(|n| (-0x8000..0x10000).contains(n))
        .map(|n| n as u16)
}

struct Meter<'a> {
    items: &'a [Item],
    places: HashMap<Label, usize>,
    /// The jumps written `jr`
    short: Vec<bool>,
    durations: &'a dyn Durations,
    part: Part,
    /// Where the two sides of a condition always meet: the length of the list for the end
    meeting: Vec<Option<usize>>,
    /// The conditions whose sides are being followed
    open: Vec<usize>,
    steps: usize
}

impl<'a> Meter<'a> {
    /// `short` is empty when the conditional jumps always last the same
    fn new(
        items: &'a [Item],
        short: Vec<bool>,
        part: Part,
        start: usize,
        durations: &'a dyn Durations
    ) -> Self {
        let mut meter = Meter {
            items,
            places: labels(items),
            short,
            durations,
            part,
            meeting: Vec::new(),
            open: Vec::new(),
            steps: 0
        };
        meter.meeting = meter.meetings(start);
        meter
    }

    fn is_end(&self, i: usize) -> bool {
        match (self.part, &self.items[i]) {
            (Part::Block(id) | Part::Turn(id), Item::TimerEnd(end)) => *end == id,
            (Part::Turn(id), Item::Timer(timer)) => timer.id == id,
            _ => false
        }
    }

    /// What may follow. The length of the list is the end.
    fn next(&self, i: usize) -> [Option<usize>; 2] {
        let end = self.items.len();
        if self.is_end(i) {
            return [Some(end), None];
        }
        let next = Some(i + 1);
        let Item::Op(op) = &self.items[i]
        else {
            return [next, None];
        };
        let target = match op.op {
            "ret" => Some(end),
            "jp" | "djnz" => Some(op.target().map_or(end, |label| self.places[&label])),
            _ => None
        };
        if op.is_final() {
            [target, None]
        }
        else {
            [next, target]
        }
    }

    /// For each item, the first one that is always reached after it
    fn meetings(&self, start: usize) -> Vec<Option<usize>> {
        let end = self.items.len();
        let mut before: Vec<Vec<usize>> = vec![Vec::new(); end + 1];
        let mut seen = vec![false; end + 1];
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            if i == end || std::mem::replace(&mut seen[i], true) {
                continue;
            }
            for next in self.next(i).into_iter().flatten() {
                before[next].push(i);
                stack.push(next);
            }
        }
        // from the end, those that come after come first
        let mut order = Vec::new();
        let mut rank = vec![usize::MAX; end + 1];
        let mut done = vec![false; end + 1];
        let mut stack = vec![(end, false)];
        while let Some((i, finished)) = stack.pop() {
            if finished {
                order.push(i);
            }
            else if !std::mem::replace(&mut done[i], true) {
                stack.push((i, true));
                stack.extend(before[i].iter().map(|b| (*b, false)));
            }
        }
        order.reverse();
        for (n, i) in order.iter().enumerate() {
            rank[*i] = n;
        }
        let mut after: Vec<Option<usize>> = vec![None; end + 1];
        after[end] = Some(end);
        loop {
            let mut changed = false;
            for i in order.iter().copied().filter(|i| *i != end) {
                let mut found: Option<usize> = None;
                for next in self.next(i).into_iter().flatten() {
                    if after[next].is_none() {
                        continue;
                    }
                    found = Some(match found {
                        None => next,
                        Some(mut a) => {
                            let mut b = next;
                            while a != b {
                                while rank[a] > rank[b] {
                                    a = after[a].expect("it has been seen");
                                }
                                while rank[b] > rank[a] {
                                    b = after[b].expect("it has been seen");
                                }
                            }
                            a
                        }
                    });
                }
                if after[i] != found {
                    after[i] = found;
                    changed = true;
                }
            }
            if !changed {
                return after;
            }
        }
    }

    /// An instruction, and whether it jumps
    fn nops(&self, i: usize, op: &Insn, jumps: bool) -> Measured<u32> {
        let is_short = self.short.get(i).copied().unwrap_or(false);
        let unknown = |reason| Failure::Unknown(i, reason);
        Ok(match op.op {
            "ret" if !op.args.is_empty() => 2 + 2 * jumps as u32,
            "djnz" if !is_short => 4,
            "djnz" => 3 + jumps as u32,
            "jp" if op.args.len() == 2 => 3 - (is_short && !jumps) as u32,
            // what follows is done by another function
            "jp" if op.target().is_none() => {
                match &op.args[0] {
                    Arg::Imm(name) => 3 + self.durations.call(name).map_err(unknown)?,
                    _ => return Err(unknown("a call by address may reach anything".into()))
                }
            },
            "call" => {
                match &op.args[0] {
                    Arg::Imm(name) if name != "0" => {
                        5 + self.durations.call(name).map_err(unknown)?
                    },
                    _ => return Err(unknown("a call by address may reach anything".into()))
                }
            },
            _ => op.nops() as u32
        })
    }

    /// The time from an item to another
    fn run(&mut self, mut i: usize, state: &mut State, stop: usize) -> Measured<u32> {
        let end = self.items.len();
        let mut time = 0u32;
        while i != stop {
            if i == end || self.is_end(i) {
                return Ok(time);
            }
            self.steps += 1;
            if self.steps > MAX_STEPS || time > MAX_TIME {
                return Err(Failure::Unknown(i, "it is too long, or never ends".into()));
            }
            let op = match &self.items[i] {
                Item::Op(op) => op,
                other => {
                    time += match other {
                        Item::Wait(nops) => *nops,
                        Item::Opaque(text) => {
                            *state = State::default();
                            self.durations
                                .assembly(text)
                                .map_err(|reason| Failure::Unknown(i, reason))?
                        },
                        _ => 0
                    };
                    i += 1;
                    continue;
                }
            };
            let target = match op.op {
                "ret" => end,
                "jp" | "djnz" => op.target().map_or(end, |label| self.places[&label]),
                "ldir" => {
                    let count = state.word(&Arg::P(Pair::BC));
                    let Some(count) = count
                    else {
                        return Err(Failure::Unknown(
                            i,
                            "the size of a copy is not known".into()
                        ));
                    };
                    state.execute(op);
                    state.set_bytes(&Arg::P(Pair::BC), [Some(0); 2]);
                    time += 6 * if count == 0 { 0x10000 } else { count as u32 } - 1;
                    i += 1;
                    continue;
                },
                _ => {
                    time += self.nops(i, op, false)?;
                    state.execute(op);
                    i += 1;
                    continue;
                }
            };
            if target == end && !matches!(self.part, Part::Function) {
                return Err(Failure::Unknown(i, "the function ends there".into()));
            }
            if op.is_final() {
                time += self.nops(i, op, true)?;
                i = target;
                continue;
            }
            let jumps = match (op.op, &op.args[0]) {
                ("djnz", _) => {
                    let b = state.regs[1].map(|b| b.wrapping_sub(1));
                    state.regs[1] = b;
                    if !self.short.get(i).copied().unwrap_or(false) {
                        state.zero = None;
                    }
                    b.map(|b| b != 0)
                },
                (_, Arg::If(condition)) => state.test(condition),
                _ => None
            };
            if let Some(jumps) = jumps {
                time += self.nops(i, op, jumps)?;
                i = if jumps { target } else { i + 1 };
                continue;
            }
            let Some(meeting) = self.meeting[i].filter(|_| !self.open.contains(&i))
            else {
                return Err(Failure::Unknown(
                    i,
                    "the number of turns of a loop is not known".into()
                ));
            };
            self.open.push(i);
            let (mut there, mut here) = (state.clone(), state.clone());
            let jumping = self.nops(i, op, true)? + self.run(target, &mut there, meeting)?;
            let staying = self.nops(i, op, false)? + self.run(i + 1, &mut here, meeting)?;
            self.open.pop();
            if jumping != staying {
                return Err(Failure::Unequal(i, staying as i64 - jumping as i64));
            }
            time += jumping;
            there.merge(&here);
            *state = there;
            i = meeting;
        }
        Ok(time)
    }
}

/// What is always true when the item `at` is reached
fn known_at(items: &[Item], at: usize) -> State {
    let places = labels(items);
    let mut before: HashMap<usize, State> = HashMap::new();
    let mut queue = vec![(0, State::default())];
    let mut result: Option<State> = None;
    while let Some((mut i, mut state)) = queue.pop() {
        while i < items.len() {
            if matches!(items[i], Item::Label(_)) {
                match before.get_mut(&i) {
                    Some(already) => {
                        state.merge(already);
                        if state == *already {
                            break;
                        }
                        *already = state.clone();
                    },
                    None => {
                        before.insert(i, state.clone());
                    }
                }
            }
            if i == at {
                match &mut result {
                    Some(result) => result.merge(&state),
                    None => result = Some(state.clone())
                }
            }
            match &items[i] {
                Item::Op(op) => {
                    if !matches!(op.op, "jp" | "djnz" | "ret") {
                        state.execute(op);
                    }
                    if op.op == "djnz" {
                        state.forget(op.effects().1);
                    }
                    if let Some(target) = op.target() {
                        queue.push((places[&target], state.clone()));
                    }
                    if op.is_final() {
                        break;
                    }
                },
                Item::Opaque(_) => state = State::default(),
                _ => {}
            }
            i += 1;
        }
    }
    result.unwrap_or_default()
}

/// Wait a little more at the place `i`
fn wait_at(items: &mut Vec<Item>, i: usize, nops: u32) {
    if let Some(Item::Wait(already)) = items.get_mut(i) {
        *already += nops;
    }
    else {
        items.insert(i, Item::Wait(nops));
    }
}

/// Make one of the sides of a condition longer
fn lengthen(items: &mut Vec<Item>, i: usize, difference: i64, nb_labels: &mut usize) {
    if difference < 0 {
        return wait_at(items, i + 1, -difference as u32);
    }
    let Item::Op(op) = &items[i]
    else {
        unreachable!("only a jump has two sides");
    };
    let label = op.target().expect("a return has been replaced");
    let uses = items
        .iter()
        .filter(|item| matches!(item, Item::Op(op) if op.target() == Some(label)))
        .count();
    let at = labels(items)[&label];
    let comes_from_above = items[..at]
        .iter()
        .rfind(|item| !matches!(item, Item::Note(_)))
        .is_none_or(|item| !matches!(item, Item::Op(op) if op.is_final()));
    if uses == 1 && !comes_from_above {
        return wait_at(items, at + 1, difference as u32);
    }
    // nobody else goes through there
    let new = *nb_labels;
    *nb_labels += 1;
    if let Item::Op(op) = &mut items[i] {
        *op.args.last_mut().expect("its target") = Arg::To(new);
    }
    items.push(Item::Label(new));
    // it costs a jump: the other side may have to wait in its turn
    if difference > 3 {
        items.push(Item::Wait(difference as u32 - 3));
    }
    items.push(Item::Op(Insn::new("jp", vec![Arg::To(label)])));
}

/// What could not be done, and the line of C where it is
pub(crate) struct Problem {
    pub timer: Option<Timer>,
    pub message: String,
    pub line: Option<String>
}

fn line_of(items: &[Item], i: usize) -> Option<String> {
    items[..i].iter().rev().find_map(|item| {
        match item {
            Item::Note(text) => Some(text.clone()),
            _ => None
        }
    })
}

/// Give their durations to all the timers, and to the function when it has one. Its
/// conditional jumps must then always be written `jp`.
pub(crate) fn adjust(
    items: &mut Vec<Item>,
    nops: Option<u32>,
    nb_labels: &mut usize,
    durations: &dyn Durations
) -> Result<(), Problem> {
    if nops.is_some() {
        conditional_returns(items, nb_labels);
    }
    // what is inside comes after
    let mut timers: Vec<Timer> = items
        .iter()
        .filter_map(|item| {
            match item {
                Item::Timer(timer) => Some(*timer),
                _ => None
            }
        })
        .collect();
    timers.reverse();
    let all = timers.into_iter().map(Some).chain(nops.map(|_| None));
    for timer in all {
        // `__nops` is the duration without `ret`, for the assembly too
        let wanted = timer.map_or(nops.unwrap_or(0) + RET, |t| t.nops);
        let mut changes = 0;
        let place = |items: &[Item], t: Timer| items.iter().position(|i| *i == Item::Timer(t));
        // the waits change nothing to it
        let known = match timer.and_then(|t| place(items, t)) {
            Some(at) => known_at(items, at),
            None => State::default()
        };
        loop {
            let (part, start) = match timer {
                None => (Part::Function, 0),
                Some(t) => {
                    let at = place(items, t);
                    let part = if t.turn {
                        Part::Turn(t.id)
                    }
                    else {
                        Part::Block(t.id)
                    };
                    (part, at.expect("nothing removes it") + 1)
                }
            };
            let end = items.len();
            let mut meter = Meter::new(items, Vec::new(), part, start, durations);
            let problem = |items: &[Item], at: Option<usize>, message: String| {
                Problem {
                    timer,
                    message,
                    line: at.and_then(|at| line_of(items, at))
                }
            };
            match meter.run(start, &mut known.clone(), end) {
                Ok(time) if time == wanted => break,
                Ok(time) if time > wanted => {
                    let more = time - wanted;
                    let what = match timer {
                        Some(Timer { turn: true, .. }) => "a turn of this loop",
                        Some(_) => "this block",
                        None => "this function"
                    };
                    let ret = if timer.is_none() { RET } else { 0 };
                    let (time, wanted) = (time - ret, wanted - ret);
                    return Err(problem(
                        items,
                        None,
                        format!("{what} lasts {time} nops, {more} more than {wanted}")
                    ));
                },
                Ok(time) => {
                    let at = match part {
                        Part::Block(id) => {
                            let end = Item::TimerEnd(id);
                            items.iter().position(|item| *item == end)
                        },
                        _ => Some(start)
                    };
                    let Some(at) = at
                    else {
                        return Err(problem(items, None, "this block has no end".into()));
                    };
                    wait_at(items, at, wanted - time);
                },
                Err(Failure::Unequal(i, difference)) => {
                    lengthen(items, i, difference, nb_labels);
                    changes += 1;
                    if changes > MAX_CHANGES {
                        return Err(problem(
                            items,
                            Some(i),
                            "the two sides of a condition cannot last the same".into()
                        ));
                    }
                },
                Err(Failure::Unknown(i, reason)) => {
                    return Err(problem(
                        items,
                        Some(i),
                        format!("the duration is not known: {reason}")
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Make all the paths of a function last the same, when it is possible: its conditional jumps
/// must then be `jp`
pub(crate) fn steady(
    items: &[Item],
    nb_labels: &mut usize,
    durations: &dyn Durations
) -> Option<Vec<Item>> {
    let mut items = items.to_vec();
    conditional_returns(&mut items, nb_labels);
    for _ in 0..MAX_CHANGES {
        let end = items.len();
        let result = Meter::new(&items, Vec::new(), Part::Function, 0, durations).run(
            0,
            &mut State::default(),
            end
        );
        match result {
            Ok(_) => return Some(items),
            Err(Failure::Unequal(i, difference)) => {
                lengthen(&mut items, i, difference, nb_labels);
            },
            Err(Failure::Unknown(..)) => return None
        }
    }
    None
}

/// `ret z` has two durations, and no side that can wait
fn conditional_returns(items: &mut Vec<Item>, nb_labels: &mut usize) {
    let mut label = None;
    for item in items.iter_mut() {
        if let Item::Op(op) = item
            && op.op == "ret"
            && let Some(condition) = op.args.pop()
        {
            let to = *label.get_or_insert_with(|| {
                *nb_labels += 1;
                *nb_labels - 1
            });
            op.op = "jp";
            op.args = vec![condition, Arg::To(to)];
        }
    }
    if let Some(label) = label {
        items.push(Item::Label(label));
        items.push(Item::Op(Insn::new("ret", Vec::new())));
    }
}

/// How long a function lasts, when it is always the same
pub(crate) fn measure(
    items: &[Item],
    optimised: bool,
    exact: bool,
    durations: &dyn Durations
) -> Option<u32> {
    let short = if optimised && !exact {
        short_jumps(items)
    }
    else {
        Vec::new()
    };
    Meter::new(items, short, Part::Function, 0, durations)
        .run(0, &mut State::default(), items.len())
        .ok()
}

/// What is modified, besides the waits, which modify nothing
pub(crate) fn clobbers(items: &[Item]) -> Regs {
    items.iter().fold(0, |all, item| all | effects(item).1)
}

/// The instructions that wait, and their size. They modify nothing, not even the flags.
pub(crate) fn wait(mut nops: u32) -> (Vec<String>, usize) {
    let (mut code, mut size) = (Vec::new(), 0);
    let mut add = |text: String, bytes: usize| {
        code.push(text);
        size += bytes;
    };
    /// A turn of the biggest loop inside the other
    const TURN: u32 = 4 * 256 + 5;
    while nops >= 15 + 2 * TURN {
        let turns = ((nops - 15) / TURN).min(256);
        add("push af : push bc".into(), 2);
        add(format!("ld c,{}", turns % 256), 2);
        add("ld b,0 : djnz $ : dec c : jr nz,$-5".into(), 7);
        add("pop bc : pop af".into(), 2);
        nops -= 15 + turns * TURN;
    }
    while nops >= 26 {
        let turns = ((nops - 8) / 4).min(256);
        add(
            format!("push bc : ld b,{} : djnz $ : pop bc", turns % 256),
            6
        );
        nops -= 8 + 4 * turns;
    }
    for (duration, text, bytes) in [
        (12, "ex (sp),hl : ex (sp),hl", 2),
        (7, "push hl : pop hl", 2),
        (3, "jr $+2", 2),
        (1, "nop", 1)
    ] {
        while nops >= duration {
            add(text.into(), bytes);
            nops -= duration;
        }
    }
    (code, size)
}

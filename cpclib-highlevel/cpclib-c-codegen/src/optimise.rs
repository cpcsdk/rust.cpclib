//! Makes the instructions of a function better. Everything is done on the list of
//! [`machine`], and the same analysis serves all the steps: what is still needed
//! after each instruction.
//!
//! The variables it is given are private: nothing else can read or write them. The
//! rest of the memory is never supposed to keep its value, as some assembly, an
//! interrupt or the hardware may use it.

use std::collections::{HashMap, HashSet};

use cpclib_c_front::ir::Label;

use crate::machine::*;

/// A variable of the function
#[derive(Clone, Debug)]
pub(crate) struct Variable {
    pub name: String,
    /// The first of those that share this name, and so the same bytes in memory
    pub home: usize
}

pub(crate) struct Optimiser {
    pub items: Vec<Item>,
    pub variables: Vec<Variable>,
    /// Where the result is when the function ends
    pub result: Regs,
    /// IX and IY can be used
    pub uses_index: bool,
    /// What has to be inserted once a walk is finished
    pub pending: Vec<(usize, Insn)>
}

/// What is needed after each item
struct Liveness {
    regs: Vec<Regs>,
    /// One bit by byte of variable
    bytes: Vec<u64>,
    stride: usize
}

impl Liveness {
    fn is_needed(&self, i: usize, var: usize, byte: u8) -> bool {
        let bit = var * 2 + byte as usize;
        self.bytes[i * self.stride + bit / 64] & (1 << (bit % 64)) != 0
    }

    fn mask(&self, i: usize, var: usize) -> u8 {
        self.is_needed(i, var, 0) as u8 | (self.is_needed(i, var, 1) as u8) << 1
    }
}

pub(crate) fn labels(items: &[Item]) -> HashMap<Label, usize> {
    items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            match item {
                Item::Label(l) => Some((*l, i)),
                _ => None
            }
        })
        .collect()
}

/// The condition that is true when this one is false
fn inverse(condition: &str) -> &'static str {
    match condition {
        "z" => "nz",
        "nz" => "z",
        "c" => "nc",
        _ => "c"
    }
}

/// What an item reads and modifies
pub(crate) fn effects(item: &Item) -> (Regs, Regs) {
    match item {
        Item::Op(op) => op.effects(),
        Item::Opaque(_) => (ALL, ALL),
        _ => (0, 0)
    }
}

impl Optimiser {
    pub fn run(&mut self) {
        self.split_variables();
        self.count_down();
        self.clean(false);
        for _ in 0..2 {
            self.stack_to_registers();
            if !self.allocate() {
                break;
            }
            self.clean(false);
        }
        if self.loops_in_registers() {
            self.clean(false);
        }
        self.stack_to_registers();
        self.clean(true);
        self.jumps();
        // what a jump has made useless
        self.clean(true);
        if self.uses_index {
            self.bytes_in_index();
        }
        self.tail_calls();
        self.last_forms();
    }

    fn clean(&mut self, late: bool) {
        // each step may help the others, but a little more is never worth a long time
        for _ in 0..8 {
            let mut changed = self.track_values(late);
            changed |= self.remove_useless();
            changed |= self.rewrite(late);
            changed |= self.remove_labels();
            self.items
                .retain(|i| !matches!(i, Item::Note(text) if text.is_empty()));
            if !changed {
                break;
            }
        }
    }

    /// The items that may follow each one
    fn successors(&self) -> Vec<[Option<usize>; 2]> {
        let places = labels(&self.items);
        self.items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let next = (i + 1 < self.items.len()).then_some(i + 1);
                match item {
                    Item::Op(op) => {
                        let target = op.target().map(|l| places[&l]);
                        if op.is_final() {
                            [None, target]
                        }
                        else {
                            [next, target]
                        }
                    },
                    _ => [next, None]
                }
            })
            .collect()
    }

    fn liveness(&self) -> Liveness {
        let n = self.items.len();
        let stride = (self.variables.len() * 2).div_ceil(64).max(1);
        let successors = self.successors();
        let uses: Vec<_> = self
            .items
            .iter()
            .map(|item| {
                let variable = match item {
                    Item::Op(op) => op.variable(),
                    _ => None
                };
                let (mut reads, writes) = effects(item);
                if matches!(item, Item::Op(op) if op.op == "ret") {
                    reads |= self.result;
                }
                (reads, writes, variable)
            })
            .collect();
        // what is needed before each item, and then after
        let mut before = vec![0 as Regs; n];
        let mut bytes_before = vec![0u64; n * stride];
        let mut regs = vec![0 as Regs; n];
        let mut bytes = vec![0u64; n * stride];
        let mut changed = true;
        while changed {
            changed = false;
            for i in (0..n).rev() {
                let mut needed = 0;
                let out = &mut bytes[i * stride..(i + 1) * stride];
                for next in successors[i].iter().flatten() {
                    needed |= before[*next];
                    for (a, b) in out.iter_mut().zip(&bytes_before[next * stride..]) {
                        *a |= b;
                    }
                }
                regs[i] = needed;
                let (reads, writes, variable) = uses[i];
                let now = needed & !writes | reads;
                changed |= now != before[i];
                before[i] = now;
                for (k, word) in out.iter().enumerate() {
                    let mut word = *word;
                    if let Some((var, mask, written)) = variable
                        && var * 2 / 64 == k
                    {
                        let mask = (mask as u64) << (var * 2 % 64);
                        if written {
                            word &= !mask;
                        }
                        else {
                            word |= mask;
                        }
                    }
                    let old = &mut bytes_before[i * stride + k];
                    changed |= *old != word;
                    *old = word;
                }
            }
        }
        Liveness {
            regs,
            bytes,
            stride
        }
    }

    // --------------------------------------------------------- variables

    /// A variable used for unrelated things becomes several ones
    fn split_variables(&mut self) {
        const MAX_WORK: usize = 20_000_000;
        let n = self.items.len();
        let successors = self.successors();
        let uses: Vec<_> = self
            .items
            .iter()
            .map(|item| {
                match item {
                    Item::Op(op) => op.variable(),
                    _ => None
                }
            })
            .collect();
        let mut by_variable: Vec<Vec<usize>> = vec![Vec::new(); self.variables.len()];
        for (i, used) in uses.iter().enumerate() {
            if let Some((var, ..)) = used {
                by_variable[*var].push(i);
            }
        }
        let nb_writes = uses.iter().flatten().filter(|u| u.2).count();
        if nb_writes * n > MAX_WORK {
            return;
        }
        let mut group: Vec<usize> = (0..n).collect();
        fn find(group: &mut [usize], mut i: usize) -> usize {
            while group[i] != i {
                group[i] = group[group[i]];
                i = group[i];
            }
            i
        }
        let mut seen = vec![0u8; n];
        for (i, used) in uses.iter().enumerate() {
            let Some((var, mask, true)) = used
            else {
                continue;
            };
            // the uses that this value reaches
            seen.fill(0);
            let mut queue: Vec<(usize, u8)> = successors[i]
                .iter()
                .flatten()
                .map(|next| (*next, *mask))
                .collect();
            while let Some((at, mut mask)) = queue.pop() {
                mask &= !seen[at];
                if mask == 0 {
                    continue;
                }
                seen[at] |= mask;
                if let Some((other, used, written)) = uses[at]
                    && other == *var
                {
                    if written {
                        mask &= !used;
                    }
                    else if mask & used != 0 {
                        let (a, b) = (find(&mut group, i), find(&mut group, at));
                        group[a] = b;
                    }
                }
                queue.extend(successors[at].iter().flatten().map(|next| (*next, mask)));
            }
        }
        for (var, places) in by_variable.iter().enumerate() {
            let mut numbers: HashMap<usize, usize> = HashMap::new();
            for place in places {
                let root = find(&mut group, *place);
                let count = numbers.len();
                let number = *numbers.entry(root).or_insert_with(|| {
                    if count == 0 {
                        return var;
                    }
                    self.variables.push(self.variables[var].clone());
                    self.variables.len() - 1
                });
                if let Item::Op(op) = &mut self.items[*place] {
                    for arg in &mut op.args {
                        if let Arg::Var(v, _) = arg {
                            *v = number;
                        }
                    }
                }
            }
        }
    }

    /// A counter that only counts goes down to 0, which needs no comparison. Done on
    /// the instructions as the generator writes them.
    fn count_down(&mut self) {
        let successors = self.successors();
        let mut places: Vec<Vec<usize>> = vec![Vec::new(); self.variables.len()];
        for (i, item) in self.items.iter().enumerate() {
            if let Item::Op(op) = item
                && let Some((var, ..)) = op.variable()
            {
                places[var].push(i);
            }
        }
        let live = self.liveness();
        for places in places {
            // the liveness of the others does not change
            if let Some(changes) = self.counter(&places, &successors, &live) {
                for (i, insn) in changes {
                    self.items[i] = Item::Op(insn);
                }
            }
        }
    }

    /// What to change when all the uses of a variable are `i = constant`, and a single
    /// `i++` followed by `i < constant`
    fn counter(
        &self,
        places: &[usize],
        successors: &[[Option<usize>; 2]],
        live: &Liveness
    ) -> Option<Vec<(usize, Insn)>> {
        let op = |i: usize| {
            match self.items.get(i) {
                Some(Item::Op(op)) => Some(op),
                _ => None
            }
        };
        let mut starts = Vec::new();
        let (mut increment, mut test) = (None, None);
        for i in places {
            let it = op(*i)?;
            match it.args.as_slice() {
                [Arg::Var(_, 0), Arg::R(R8::A)] => {
                    let before = op(i.checked_sub(1)?)?;
                    match (before.op, before.args.as_slice()) {
                        ("xor", [Arg::R(R8::A)]) => starts.push((i - 1, 0)),
                        ("ld", [Arg::R(R8::A), Arg::Imm(n)]) => {
                            starts.push((i - 1, n.parse::<u8>().ok()?));
                        },
                        ("inc", [Arg::R(R8::A)]) if increment == Some(i.checked_sub(2)?) => {},
                        _ => return None
                    }
                },
                [Arg::R(R8::A), Arg::Var(_, 0)] if it.op == "ld" => {
                    let next = op(i + 1)?;
                    match (next.op, next.args.as_slice()) {
                        ("inc", [Arg::R(R8::A)])
                            if increment.is_none()
                                && op(i + 2)?.op == "ld"
                                && op(i + 2)?.args == [it.args[1].clone(), R8::A.into()] =>
                        {
                            increment = Some(*i);
                        },
                        ("cp", [Arg::Imm(end)]) if test.is_none() => {
                            let jump = op(i + 2)?;
                            if jump.op != "jp" || jump.args[0] != Arg::If("c") {
                                return None;
                            }
                            test = Some((*i, end.parse::<u8>().ok()?));
                        },
                        _ => return None
                    }
                },
                _ => return None
            }
        }
        let (increment, (test, end)) = (increment?, test?);
        if test < increment + 3
            || !self.items[increment + 3..test]
                .iter()
                .all(|item| matches!(item, Item::Label(_) | Item::Note(_)))
            || starts.iter().any(|(_, start)| *start >= end)
        {
            return None;
        }
        // nothing else uses what the registers and the flags become
        if [increment + 2, test + 2]
            .into_iter()
            .chain(starts.iter().map(|(i, _)| i + 1))
            .any(|i| live.regs[i] & (A | FLAGS) != 0)
        {
            return None;
        }
        // once it has ended, it does not go on without a new start
        let mut seen = vec![false; self.items.len()];
        let mut queue = vec![test + 3];
        while let Some(i) = queue.pop() {
            if i >= seen.len() || std::mem::replace(&mut seen[i], true) {
                continue;
            }
            if i == increment {
                return None;
            }
            if !starts.iter().any(|(start, _)| start + 1 == i) {
                queue.extend(successors[i].iter().flatten());
            }
        }
        let mut changes: Vec<(usize, Insn)> = starts
            .into_iter()
            .map(|(i, start)| (i, Insn::ld(R8::A, Arg::Imm((end - start).to_string()))))
            .collect();
        let mut jump = op(test + 2)?.clone();
        jump.args[0] = Arg::If("nz");
        changes.extend([
            (increment + 1, Insn::new("dec", vec![R8::A.into()])),
            (test + 1, Insn::new("or", vec![R8::A.into()])),
            (test + 2, jump)
        ]);
        Some(changes)
    }

    /// How often each item runs, more or less
    fn weights(&self) -> Vec<u64> {
        const MAX_DEPTH: u32 = 5;
        let places = labels(&self.items);
        let mut depth = vec![0u32; self.items.len()];
        for (i, item) in self.items.iter().enumerate() {
            if let Item::Op(op) = item
                && let Some(to) = op.target().map(|l| places[&l])
                && to < i
            {
                depth[to..=i].iter_mut().for_each(|d| *d += 1);
            }
        }
        depth
            .into_iter()
            .map(|d| 8u64.pow(d.min(MAX_DEPTH)))
            .collect()
    }

    /// Give registers to the variables. Says whether one has received some.
    fn allocate(&mut self) -> bool {
        let mut weights = self.weights();
        let mut gains = vec![0u64; self.variables.len()];
        let mut masks = vec![0u8; self.variables.len()];
        for (item, weight) in self.items.iter().zip(&weights) {
            if let Item::Op(op) = item
                && let Some((var, mask, _)) = op.variable()
            {
                gains[var] += weight * op.nops() as u64;
                masks[var] |= mask;
            }
        }
        let mut order: Vec<usize> = (0..gains.len()).filter(|v| gains[*v] != 0).collect();
        order.sort_by_key(|v| (std::cmp::Reverse(gains[*v]), *v));

        let counters: HashSet<usize> = self
            .items
            .windows(3)
            .filter_map(|items| {
                match items {
                    [Item::Op(dec), Item::Op(store), Item::Op(jump)]
                        if dec.op == "dec" && jump.op == "jp" && jump.args[0] == Arg::If("nz") =>
                    {
                        store.variable().map(|(var, ..)| var)
                    },
                    _ => None
                }
            })
            .collect();

        let mut changed = false;
        let mut live = self.liveness();
        for var in order {
            let choices: Vec<[R8; 2]> = match masks[var] {
                // for `djnz`
                1 if counters.contains(&var) => [1, 2, 4, 3, 6, 5].map(|r| [R8(r), R8(r)]).to_vec(),
                1 => [2, 1, 4, 3, 6, 5].map(|r| [R8(r), R8(r)]).to_vec(),
                2 => [1, 2, 3, 4, 5, 6].map(|r| [R8(r), R8(r)]).to_vec(),
                _ => {
                    [Pair::BC, Pair::DE, Pair::HL]
                        .map(|p| [p.low(), p.high()])
                        .to_vec()
                },
            };
            let mut best: Option<(u64, [R8; 2])> = None;
            for choice in choices {
                if let Some(cost) = self.cost(var, choice, &live, &weights)
                    && best.is_none_or(|(other, _)| cost < other)
                {
                    best = Some((cost, choice));
                }
            }
            if let Some((cost, choice)) = best
                && cost < gains[var]
            {
                self.assign(var, choice);
                live = self.liveness();
                weights = self.weights();
                changed = true;
            }
        }
        changed
    }

    /// The cost of a variable once in these registers, or `None` when they are not free
    fn cost(&self, var: usize, choice: [R8; 2], live: &Liveness, weights: &[u64]) -> Option<u64> {
        let mut total = 0;
        for (i, item) in self.items.iter().enumerate() {
            let mut writes = effects(item).1;
            let needed = live.mask(i, var);
            if let Item::Op(op) = item
                && let Some((other, mask, written)) = op.variable()
                && other == var
            {
                // nothing is copied between them and the other registers
                if op
                    .args
                    .iter()
                    .any(|a| matches!(a, Arg::P(p) if !p.has_halves()))
                {
                    return None;
                }
                // where each byte goes, or comes from
                let places = other_bytes(op, mask);
                if written {
                    for (byte, place) in places.iter().enumerate() {
                        // something else is there, and is still needed
                        if mask & (1 << byte) != 0
                            && live.regs[i] & choice[byte].bit() != 0
                            && *place != Some(choice[byte])
                        {
                            return None;
                        }
                    }
                }
                else {
                    if op.through_hl() {
                        writes &= !(H | L);
                        if op.op == "ld" {
                            writes |= op.args[0].bits();
                        }
                    }
                    for (byte, place) in places.iter().enumerate() {
                        // it stays where it is
                        if *place == Some(choice[byte]) {
                            writes &= !choice[byte].bit();
                        }
                    }
                }
                let moves = places
                    .iter()
                    .enumerate()
                    .filter(|(byte, place)| {
                        mask & (1 << byte) != 0 && **place != Some(choice[*byte])
                    })
                    .count() as u64;
                total += weights[i] * moves;
            }
            for byte in 0..2 {
                if needed & (1 << byte) != 0 && writes & choice[byte as usize].bit() != 0 {
                    return None;
                }
            }
        }
        Some(total)
    }

    /// Use registers in the place of a variable
    fn assign(&mut self, var: usize, choice: [R8; 2]) {
        let mut items = Vec::with_capacity(self.items.len());
        for item in std::mem::take(&mut self.items) {
            let Item::Op(mut op) = item
            else {
                items.push(item);
                continue;
            };
            let Some((_, mask, written)) = op.variable().filter(|(v, ..)| *v == var)
            else {
                items.push(Item::Op(op));
                continue;
            };
            if op.op != "ld" {
                let byte = (mask >> 1) as usize;
                *op.args.last_mut().unwrap() = choice[byte].into();
                items.push(Item::Op(op));
                continue;
            }
            let places = other_bytes(&op, mask);
            for byte in [1, 0] {
                let (Some(other), true) = (places[byte], mask & (1 << byte) != 0)
                else {
                    continue;
                };
                if other != choice[byte] {
                    let (to, from) = if written {
                        (choice[byte], other)
                    }
                    else {
                        (other, choice[byte])
                    };
                    items.push(Item::Op(Insn::ld(to, from)));
                }
            }
        }
        self.items = items;
    }

    /// A variable that has no register of its own can have one during a loop that leaves
    /// it free: it is loaded before, and stored after
    fn loops_in_registers(&mut self) -> bool {
        const MAX_WORK: usize = 800_000;
        let mut loops: Vec<(usize, Label)> = self
            .items
            .iter()
            .filter_map(|item| {
                match item {
                    Item::Label(top) => self.region(*top).map(|(a, b)| (b - a, *top)),
                    _ => None
                }
            })
            .collect();
        // the inner ones first
        loops.sort_unstable();
        let mut work = 0;
        let mut changed = false;
        for (_, top) in loops {
            let Some((start, end)) = self.region(top)
            else {
                continue;
            };
            // nothing survives this
            let all = B | C | D | E | H | L;
            if self.items[start..=end]
                .iter()
                .any(|item| effects(item).1 & all == all)
            {
                continue;
            }
            let mut variables: Vec<usize> = self.items[start..=end]
                .iter()
                .filter_map(|item| {
                    match item {
                        Item::Op(op) => op.variable().map(|(var, ..)| var),
                        _ => None
                    }
                })
                .collect();
            variables.sort_unstable();
            variables.dedup();
            for var in variables {
                work += self.items.len();
                if work > MAX_WORK {
                    return changed;
                }
                changed |= self.in_register_during(top, var);
            }
        }
        changed
    }

    /// The bytes that are still in memory go to the halves of IX and IY, slower than the other
    /// registers but faster than the memory
    fn bytes_in_index(&mut self) {
        let weights = self.weights();
        let live = self.liveness();
        let mut gains: HashMap<usize, u64> = HashMap::new();
        for (item, weight) in self.items.iter().zip(&weights) {
            if let Item::Op(op) = item
                && let Some((var, ..)) = op.variable()
            {
                *gains.entry(var).or_default() += weight * op.nops() as u64;
            }
        }
        let mut order: Vec<(usize, u64)> = gains.into_iter().collect();
        order.sort_by_key(|(var, gain)| (std::cmp::Reverse(*gain), *var));
        let is_needed = |i: usize, var: usize| live.mask(i, var) != 0;
        let mut halves: Vec<Half> = (0..Half::COUNT)
            .map(Half)
            .filter(|half| {
                // nothing else waits for it
                !self
                    .items
                    .iter()
                    .any(|item| effects(item).0 & half.bits() != 0)
            })
            .collect();
        // `ld h,ixl` does not exist: what it can go through
        let between = |i: usize| (0..5).map(R8).find(|r| live.regs[i] & r.bit() == 0);
        let mut chosen: HashMap<usize, Half> = HashMap::new();
        for (var, _) in order {
            let fits = |i: usize, item: &Item| {
                match item {
                    Item::Op(op) if op.variable().is_some_and(|(v, ..)| v == var) => {
                        match (op.op, op.args.as_slice()) {
                            ("ld", args) if args.iter().any(|a| matches!(a, Arg::P(_))) => false,
                            ("ld", [Arg::R(R8(5 | 6)), _]) => between(i).is_some(),
                            ("ld", [_, Arg::R(R8(5 | 6))]) => false,
                            _ => true
                        }
                    },
                    _ => true
                }
            };
            if !self.items.iter().enumerate().all(|(i, item)| fits(i, item)) {
                continue;
            }
            let free = halves.iter().position(|half| {
                !self
                    .items
                    .iter()
                    .enumerate()
                    .any(|(i, item)| effects(item).1 & half.bits() != 0 && is_needed(i, var))
            });
            if let Some(free) = free {
                chosen.insert(var, halves.remove(free));
            }
        }
        let mut items = Vec::with_capacity(self.items.len());
        for (i, item) in std::mem::take(&mut self.items).into_iter().enumerate() {
            let Item::Op(mut op) = item
            else {
                items.push((i, item));
                continue;
            };
            let half = op.variable().and_then(|(var, ..)| chosen.get(&var));
            if let Some(half) = half {
                for arg in &mut op.args {
                    if matches!(arg, Arg::Var(..)) {
                        *arg = Arg::X(*half);
                    }
                }
                if let ("ld", [Arg::R(to @ R8(5 | 6)), from]) = (op.op, op.args.as_slice()) {
                    let by = between(i).expect("it has been verified");
                    items.push((i, Item::Op(Insn::ld(by, from.clone()))));
                    op = Insn::ld(*to, by);
                }
            }
            items.push((i, Item::Op(op)));
        }
        // `inc` and `dec` can be done there
        for k in 2..items.len() {
            if let [
                (_, Item::Op(load)),
                (_, Item::Op(step)),
                (i, Item::Op(store))
            ] = &items[k - 2..=k]
                && matches!(step.op, "inc" | "dec")
                && step.args == [Arg::R(R8::A)]
                && let ("ld", [Arg::R(R8::A), from @ Arg::X(_)]) = (load.op, load.args.as_slice())
                && store.op == "ld"
                && store.args == [from.clone(), R8::A.into()]
                && live.regs[*i] & A == 0
            {
                let step = Insn::new(step.op, vec![from.clone()]);
                items[k].1 = Item::Op(step);
                items[k - 1].1 = Item::Note(String::new());
                items[k - 2].1 = Item::Note(String::new());
            }
        }
        self.items = items
            .into_iter()
            .map(|(_, item)| item)
            .filter(|item| !matches!(item, Item::Note(text) if text.is_empty()))
            .collect();
    }

    /// The registers needed before an item
    fn needed_before(&self, i: usize, live: &Liveness) -> Regs {
        let (mut reads, writes) = effects(&self.items[i]);
        if matches!(&self.items[i], Item::Op(op) if op.op == "ret") {
            reads |= self.result;
        }
        live.regs[i] & !writes | reads
    }

    /// The first and the last item of the loop that begins at this label
    fn region(&self, top: Label) -> Option<(usize, usize)> {
        let start = self.items.iter().position(|i| *i == Item::Label(top))?;
        let end = self.items.iter().rposition(
            |item| matches!(item, Item::Op(op) if op.op == "jp" && op.target() == Some(top))
        )?;
        (end > start).then_some((start, end))
    }

    fn in_register_during(&mut self, top: Label, var: usize) -> bool {
        let Some((start, end)) = self.region(top)
        else {
            return false;
        };
        let places = labels(&self.items);
        let inside = |i: usize| (start..=end).contains(&i);
        let live = self.liveness();
        let weights = self.weights();
        let (mut mask, mut is_written, mut before) = (0, false, 0);
        for (item, weight) in self.items[start..=end].iter().zip(&weights[start..]) {
            if let Item::Op(op) = item
                && let Some((_, bytes, written)) = op.variable().filter(|(v, ..)| *v == var)
            {
                mask |= bytes;
                is_written |= written;
                before += weight * op.nops() as u64;
            }
        }
        // the only way in is before the label, or a jump there to the test of the loop
        let Some(previous) = (0..start)
            .rev()
            .find(|i| !matches!(self.items[*i], Item::Note(_)))
        else {
            return false;
        };
        let target = |i: usize| {
            match &self.items[i] {
                Item::Op(op) => op.target().map(|l| places[&l]),
                _ => None
            }
        };
        let entry = match &self.items[previous] {
            Item::Op(op) if op.is_final() => previous,
            _ => start
        };
        let enters = |i: &usize| !inside(*i) && target(*i).is_some_and(inside);
        let expected = if entry == previous {
            Some(previous)
        }
        else {
            None
        };
        if (0..self.items.len()).find(enters) != expected
            || (0..self.items.len()).filter(enters).count() > 1
        {
            return false;
        }
        // what jumps out of it cannot store the variable
        let is_needed = |i: usize| {
            live.mask(i, var) != 0
                || matches!(&self.items[i], Item::Op(op)
                    if op.variable().is_some_and(|(v, _, written)| v == var && !written))
        };
        if is_written
            && (start..=end).any(|i| target(i).is_some_and(|to| !inside(to) && is_needed(to)))
        {
            return false;
        }
        let falls = matches!(&self.items[end], Item::Op(op) if !op.is_final());
        let stores = is_written && falls && end + 1 < self.items.len() && is_needed(end + 1);

        let free = !self.needed_before(entry, &live);
        let needed_after = match stores {
            true => self.needed_before(end + 1, &live),
            false => 0
        };
        let (by, choices): (Arg, Vec<[R8; 2]>) = if mask == 3 {
            (
                Pair::HL.into(),
                [Pair::HL, Pair::DE, Pair::BC]
                    .map(|p| [p.low(), p.high()])
                    .to_vec()
            )
        }
        else {
            // A is needed to read the memory
            if free & A == 0 || needed_after & A != 0 {
                return false;
            }
            (
                R8::A.into(),
                (1..7).map(|r| [R8(r), R8(r)]).collect::<Vec<_>>()
            )
        };
        let new = self.variables.len();
        for choice in choices {
            let bits = choice[0].bit() | choice[1].bit();
            // the variable goes through the pair, before and after
            if free & bits != bits || (mask == 3 && needed_after & bits != 0) {
                continue;
            }
            // a pair is loaded at once
            let by = if mask == 3 {
                let pair = [Pair::BC, Pair::DE, Pair::HL]
                    .into_iter()
                    .find(|p| p.low() == choice[0]);
                Arg::P(pair.expect("a pair"))
            }
            else {
                by.clone()
            };
            let offset = (mask == 2) as u8;
            let (old, register) = (Arg::Var(var, offset), Arg::Var(new, offset));
            let mut items = self.items.clone();
            for item in &mut items[start..=end] {
                if let Item::Op(op) = item {
                    for arg in &mut op.args {
                        if let Arg::Var(v, _) = arg
                            && *v == var
                        {
                            *v = new;
                        }
                    }
                }
            }
            let mut extra = vec![(entry, Insn::ld(by.clone(), old.clone()))];
            if stores {
                extra.push((end + 1, Insn::ld(old, by.clone())));
                items.insert(end + 1, Item::Op(extra[1].1.clone()));
                items.insert(end + 1, Item::Op(Insn::ld(by.clone(), register.clone())));
            }
            items.insert(entry, Item::Op(Insn::ld(register, by)));
            items.insert(entry, Item::Op(extra[0].1.clone()));
            let extra: u64 = extra
                .iter()
                .map(|(i, op)| weights[*i] * op.nops() as u64)
                .sum();

            let old_items = std::mem::replace(&mut self.items, items);
            self.variables.push(Variable {
                name: self.variables[var].name.clone(),
                home: new
            });
            let cost = self.cost(new, choice, &self.liveness(), &self.weights());
            if cost.is_some_and(|cost| cost + extra < before) {
                self.assign(new, choice);
                return true;
            }
            self.items = old_items;
            self.variables.pop();
        }
        false
    }

    /// What is only pushed for a while can wait in a register
    fn stack_to_registers(&mut self) {
        let mut live = self.liveness();
        let mut i = 0;
        while i < self.items.len() {
            let start = i;
            i += 1;
            let Item::Op(push) = &self.items[start]
            else {
                continue;
            };
            let (true, Some(Arg::P(from))) = (push.op == "push", push.args.first().cloned())
            else {
                continue;
            };
            let mut depth = 0;
            let mut used: Regs = 0;
            let mut found = None;
            for (j, item) in self.items.iter().enumerate().skip(start + 1) {
                match item {
                    Item::Op(op) if op.op == "push" => depth += 1,
                    Item::Op(op) if op.op == "pop" => {
                        if depth == 0 {
                            found = Some((j, op.args[0].clone()));
                            break;
                        }
                        depth -= 1;
                    },
                    Item::Op(op) if op.op == "ret" => break,
                    _ => {}
                }
                let (reads, writes) = effects(item);
                used |= reads | writes;
            }
            let Some((end, Arg::P(to))) = found
            else {
                continue;
            };
            // an interrupt gives back the flags with A, and only `pop af` can do it
            if from == Pair::AF && live.regs[end] & FLAGS != 0 && used & (A | FLAGS) != 0 {
                continue;
            }
            let free = |regs: Regs| (used | live.regs[start]) & regs == 0;
            let moves = |to: R8, from: R8| (to != from).then(|| Item::Op(Insn::ld(to, from)));
            let (first, last): (Vec<_>, Vec<_>) = if from == Pair::AF {
                // A is in A, or in the first half of another pair
                let to = match to {
                    Pair::AF => R8::A,
                    Pair::IX | Pair::IY => continue,
                    pair => pair.high()
                };
                // what is needed after and is not touched between is also needed here
                let mut candidates = vec![to];
                candidates.extend([2, 1, 4, 3, 6, 5].map(R8));
                let Some(reg) = candidates
                    .into_iter()
                    .find(|r| *r != R8::A && free(r.bit()) || *r == R8::A && used & A == 0)
                else {
                    continue;
                };
                (vec![moves(reg, R8::A)], vec![moves(to, reg)])
            }
            else {
                if !from.has_halves() || !to.has_halves() {
                    continue;
                }
                let mut candidates = vec![to, from];
                candidates.extend([Pair::BC, Pair::DE]);
                let Some(pair) = candidates.into_iter().find(|p| {
                    if *p == from {
                        used & p.bits() == 0
                    }
                    else {
                        free(p.bits())
                    }
                })
                else {
                    continue;
                };
                (
                    vec![
                        moves(pair.high(), from.high()),
                        moves(pair.low(), from.low()),
                    ],
                    vec![moves(to.high(), pair.high()), moves(to.low(), pair.low())]
                )
            };
            self.items
                .splice(end..=end, last.into_iter().flatten().collect::<Vec<_>>());
            self.items.splice(
                start..=start,
                first.into_iter().flatten().collect::<Vec<_>>()
            );
            live = self.liveness();
            i = start;
        }
    }

    // ------------------------------------------------------------ values

    /// Follow what the registers and the variables contain, to forget the loads that
    /// change nothing. `late`: the registers are given, so a value can be taken from
    /// any that has it.
    fn track_values(&mut self, late: bool) -> bool {
        let live = self.liveness();
        let mut values = Values {
            homes: self.variables.iter().map(|v| v.home).collect(),
            ..Default::default()
        };
        let mut changed = false;
        let places = labels(&self.items);
        let mut done = 0;
        for i in 0..self.items.len() {
            if i < done {
                continue;
            }
            if late && let Some((end, steps)) = self.near(i, &mut values, &live) {
                changed = true;
                steps.iter().for_each(|insn| values.execute(insn));
                let mut steps = steps.into_iter();
                for item in &mut self.items[i..end] {
                    // the comments stay
                    if matches!(item, Item::Op(_)) {
                        *item = match steps.next() {
                            Some(insn) => Item::Op(insn),
                            None => Item::Note(String::new())
                        };
                    }
                }
                self.pending.extend(steps.map(|insn| (end, insn)));
                done = end;
                continue;
            }
            if let Item::Op(op) = &self.items[i]
                && op.op == "jp"
                && op.args.len() == 1
                && let Some(to) = op.target()
                && let Some(label) = self.known_branch(&values, places[&to], &places, &live)
                && label != to
            {
                self.items[i] = Item::Op(Insn::new("jp", vec![Arg::To(label)]));
                changed = true;
                continue;
            }
            let Item::Op(op) = &self.items[i]
            else {
                if matches!(self.items[i], Item::Label(_) | Item::Opaque(_)) {
                    values.forget();
                }
                continue;
            };
            let mut new: Option<Vec<Insn>> = None;
            let mut current = op.clone();
            if late && let Some(better) = values.better_operands(&current) {
                current = better;
                new = Some(vec![current.clone()]);
            }
            if values.is_useless(&current, live.regs[i]) {
                new = Some(Vec::new());
            }
            else if late && let Some(moves) = values.take_from_registers(&current) {
                new = Some(moves);
            }
            match &new {
                Some(insns) => insns.iter().for_each(|insn| values.execute(insn)),
                None => values.execute(&current)
            }
            if let Some(mut insns) = new {
                changed = true;
                self.items[i] = match insns.len() {
                    0 => Item::Note(String::new()),
                    1 => Item::Op(insns.remove(0)),
                    _ => {
                        // both halves of a pair: there is no room for the second one yet
                        let second = insns.pop().unwrap();
                        self.pending.push((i + 1, second));
                        Item::Op(insns.remove(0))
                    }
                };
            }
        }
        for (at, insn) in std::mem::take(&mut self.pending).into_iter().rev() {
            self.items.insert(at, Item::Op(insn));
        }
        changed
    }

    /// A pair receives an address, such as the one of a member of a structure, when it
    /// has one that is near: how to go there, and the end of what this replaces
    fn near(&self, i: usize, values: &mut Values, live: &Liveness) -> Option<(usize, Vec<Insn>)> {
        let mut next = i;
        // the next instruction, and the place after it
        let mut take = || {
            loop {
                match self.items.get(next)? {
                    Item::Op(op) if !op.keep => {
                        next += 1;
                        return Some((next, op));
                    },
                    Item::Note(_) if next > i => next += 1,
                    _ => return None
                }
            }
        };
        let (mut end, first) = take()?;
        if first.op != "ld" {
            return None;
        }
        let (pair, wanted, mut cost) = match first.args.as_slice() {
            [Arg::P(p), Arg::Var(v, 0)] if p.has_halves() => {
                let bytes = [values.byte(*v, 1), values.byte(*v, 0)];
                (*p, values.word(bytes), first.nops())
            },
            [Arg::R(_), Arg::R(_)] => {
                let (place, second) = take()?;
                let (to, from) = pair_copy(first, second)?;
                end = place;
                (to, values.word_of(from), first.nops() + second.nops())
            },
            _ => return None
        };
        let here = values.word_of(pair);
        if here.0 != wanted.0 {
            return None;
        }
        let mut by = wanted.1.wrapping_sub(here.1);
        // what is added next
        while let Some((place, op)) = take() {
            cost += op.nops();
            if on_pair(op, "inc") == Some(pair) {
                by = by.wrapping_add(1);
            }
            else if on_pair(op, "dec") == Some(pair) {
                by = by.wrapping_sub(1);
            }
            else if let ("ld", [Arg::P(Pair::DE), Arg::Imm(n)]) = (op.op, op.args.as_slice())
                && let Ok(n) = n.parse::<i32>()
                && let Some((place, add)) = take()
                && pair == Pair::HL
                && *add == Insn::new("add", vec![Pair::HL.into(), Pair::DE.into()])
                && live.regs[place - 1] & (D | E | FC) == 0
            {
                by = by.wrapping_add(n as i16);
                cost += add.nops();
                end = place;
                break;
            }
            else {
                cost -= op.nops();
                break;
            }
            end = place;
        }
        let count = by.unsigned_abs() as usize;
        let step = Insn::new(if by > 0 { "inc" } else { "dec" }, vec![pair.into()]);
        (count * step.nops() < cost).then(|| (end, vec![step; count]))
    }

    /// Where the test that starts at the item `i` jumps, when it is already known: most
    /// of the loops run at least once
    fn known_branch(
        &self,
        values: &Values,
        i: usize,
        places: &HashMap<Label, usize>,
        live: &Liveness
    ) -> Option<Label> {
        let number = |value: Option<&Value>| {
            match value {
                Some(Value::Number(n)) => Some(*n),
                _ => None
            }
        };
        let mut regs: [Option<u8>; 7] = std::array::from_fn(|r| number(values.regs[r].as_ref()));
        let (mut zero, mut carry) = (None, None);
        let mut written = 0;
        for item in &self.items[i..] {
            let op = match item {
                Item::Op(op) => op,
                Item::Label(_) | Item::Note(_) => continue,
                _ => return None
            };
            if op.keep || op.through_hl() {
                return None;
            }
            written |= op.effects().1;
            let get = |arg: &Arg, byte: u8| {
                match arg {
                    Arg::R(r) => regs[r.index()],
                    Arg::Imm(text) => Some((text.parse::<i32>().ok()? >> (8 * byte)) as u8),
                    Arg::Var(v, offset) => number(values.bytes.get(&(*v, offset + byte))),
                    _ => None
                }
            };
            match (op.op, op.args.as_slice()) {
                ("ld", [Arg::R(r), from]) => regs[r.index()] = Some(get(from, 0)?),
                ("ld", [Arg::P(p), from]) if p.has_halves() => {
                    let (low, high) = (get(from, 0)?, get(from, 1)?);
                    (regs[p.low().index()], regs[p.high().index()]) = (Some(low), Some(high));
                },
                ("or", [from]) => {
                    let result = regs[0]? | get(from, 0)?;
                    (regs[0], zero, carry) = (Some(result), Some(result == 0), Some(false));
                },
                ("cp", [from]) => {
                    let (a, b) = (regs[0]?, get(from, 0)?);
                    (zero, carry) = (Some(a == b), Some(a < b));
                },
                ("sub", [from]) => {
                    let (a, b) = (regs[0]?, get(from, 0)?);
                    (regs[0], zero, carry) = (Some(a.wrapping_sub(b)), Some(a == b), Some(a < b));
                },
                ("sbc", [Arg::R(R8::A), from @ Arg::Imm(_)]) => {
                    let (a, b) = (regs[0]? as i32, get(from, 0)? as i32 + carry? as i32);
                    let result = (a - b) as u8;
                    (regs[0], zero, carry) = (Some(result), Some(result == 0), Some(a < b));
                },
                ("jp", [Arg::If(condition), Arg::To(to)]) => {
                    let taken = match *condition {
                        "z" => zero?,
                        "nz" => !zero?,
                        "c" => carry?,
                        _ => !carry?
                    };
                    return (taken && live.regs[places[to]] & written == 0).then_some(*to);
                },
                _ => return None
            }
        }
        None
    }

    /// The labels nothing uses stop the other steps, and so do the jumps to what follows
    fn remove_labels(&mut self) -> bool {
        let is_next = |i: usize, label: Label| {
            self.items[i + 1..]
                .iter()
                .take_while(|item| matches!(item, Item::Label(_) | Item::Note(_)))
                .any(|item| *item == Item::Label(label))
        };
        let mut used = HashSet::new();
        let mut useless = HashSet::new();
        for (i, item) in self.items.iter().enumerate() {
            if let Item::Op(op) = item
                && let Some(to) = op.target()
            {
                if op.op == "jp" && is_next(i, to) {
                    useless.insert(i);
                }
                else {
                    used.insert(to);
                }
            }
        }
        let before = self.items.len();
        let mut i = 0;
        self.items.retain(|item| {
            i += 1;
            match item {
                Item::Label(l) => used.contains(l),
                _ => !useless.contains(&(i - 1))
            }
        });
        self.items.len() != before
    }

    /// Forget what computes something nobody needs
    fn remove_useless(&mut self) -> bool {
        let live = self.liveness();
        let mut i = 0;
        let before = self.items.len();
        self.items.retain(|item| {
            let at = i;
            i += 1;
            let Item::Op(op) = item
            else {
                return true;
            };
            if op.has_effects() || op.effects().1 & live.regs[at] != 0 {
                return true;
            }
            matches!(op.variable(), Some((var, mask, true)) if live.mask(at, var) & mask != 0)
        });
        self.items.len() != before
    }

    // ------------------------------------------------------------- jumps

    fn jumps(&mut self) {
        for _ in 0..8 {
            let places = labels(&self.items);
            let first_op = |mut i: usize| {
                while matches!(
                    self.items.get(i),
                    Some(Item::Label(_) | Item::Note(_) | Item::Mark(_))
                ) {
                    i += 1;
                }
                i
            };
            let mut changes: Vec<(usize, Option<Insn>)> = Vec::new();
            for (i, item) in self.items.iter().enumerate() {
                let Item::Op(op) = item
                else {
                    continue;
                };
                if op.op != "jp" {
                    continue;
                }
                let Some(target) = op.target()
                else {
                    continue;
                };
                let next = first_op(i + 1);
                let there = first_op(places[&target]);
                if next == there {
                    changes.push((i, None));
                    continue;
                }
                match self.items.get(there) {
                    // a jump to a jump
                    Some(Item::Op(other))
                        if other.op == "jp"
                            && other.args.len() == 1
                            && other.target().is_some_and(|t| t != target) =>
                    {
                        let mut new = op.clone();
                        *new.args.last_mut().unwrap() = other.args[0].clone();
                        changes.push((i, Some(new)));
                        continue;
                    },
                    Some(Item::Op(other)) if other.op == "ret" && op.args.len() == 1 => {
                        changes.push((i, Some(other.clone())));
                        continue;
                    },
                    _ => {}
                }
                // over a jump
                if let Some(Arg::If(condition)) = op.args.first()
                    && let over = (i + 1..there)
                        .find(|j| !matches!(self.items[*j], Item::Note(_)))
                        .unwrap_or(i + 1)
                    && let Some(Item::Op(other)) = self.items.get(over)
                    && other.op == "jp"
                    && other.args.len() == 1
                    && other.target().is_some()
                    && first_op(over + 1) == there
                {
                    let condition = Arg::If(inverse(condition));
                    let new = Insn::new("jp", vec![condition, other.args[0].clone()]);
                    changes.push((i, Some(new)));
                    changes.push((over, None));
                }
            }
            let mut done = vec![false; self.items.len()];
            for (i, new) in &changes {
                // both may concern the same jump
                if std::mem::replace(&mut done[*i], true) {
                    continue;
                }
                self.items[*i] = match new {
                    Some(insn) => Item::Op(insn.clone()),
                    None => Item::Note(String::new())
                };
            }
            // what nothing reaches
            let used: HashSet<Label> = self
                .items
                .iter()
                .filter_map(|item| {
                    match item {
                        Item::Op(op) => op.target(),
                        _ => None
                    }
                })
                .collect();
            let before = self.items.len();
            let mut reached = true;
            self.items.retain(|item| {
                match item {
                    Item::Label(l) => {
                        reached |= used.contains(l);
                        used.contains(l)
                    },
                    Item::Opaque(_) => {
                        reached = true;
                        true
                    },
                    Item::Note(text) => !text.is_empty(),
                    Item::Mark(_) | Item::Wait(_) | Item::Timer(_) | Item::TimerEnd(_) => reached,
                    Item::Op(op) => {
                        let keep = reached;
                        if op.is_final() {
                            reached = false;
                        }
                        keep
                    }
                }
            });
            if changes.is_empty() && self.items.len() == before {
                break;
            }
        }
    }

    /// `call` then `ret`: a jump is enough
    fn tail_calls(&mut self) {
        for i in 1..self.items.len() {
            if !matches!(&self.items[i], Item::Op(op) if op.op == "ret") {
                continue;
            }
            let Item::Op(call) = &mut self.items[i - 1]
            else {
                continue;
            };
            // the address of the others is written in the instruction
            if call.op != "call" || call.args[0] == Arg::Imm("0".into()) {
                continue;
            }
            call.op = "jp";
            if call.args[0] == Arg::Imm("__rt_call_hl".into()) {
                call.args[0] = Arg::Ind(Pair::HL);
            }
            self.items[i] = Item::Note(String::new());
        }
        self.items
            .retain(|i| !matches!(i, Item::Note(text) if text.is_empty()));
    }
}

impl Optimiser {
    /// `djnz`, `inc (hl)`, and the returns that depend on a condition. They come last: the other
    /// steps do not know them.
    fn last_forms(&mut self) {
        let live = self.liveness();
        let places = labels(&self.items);
        for i in 0..self.items.len() {
            let Item::Op(op) = &self.items[i]
            else {
                continue;
            };
            let Some(to) = op.target().filter(|_| op.op == "jp" && op.args.len() == 2)
            else {
                continue;
            };
            let returns = self.items[places[&to]..]
                .iter()
                .find(|item| !matches!(item, Item::Label(_) | Item::Note(_)))
                .is_some_and(|item| matches!(item, Item::Op(op) if op.op == "ret"));
            if returns {
                self.items[i] = Item::Op(Insn::new("ret", vec![op.args[0].clone()]));
                continue;
            }
            // over a return
            let mut next = (i + 1..).filter(|j| !matches!(self.items.get(*j), Some(Item::Note(_))));
            if let (Some(over), Some(label)) = (next.next(), next.next())
                && matches!(self.items.get(over), Some(Item::Op(op)) if op.op == "ret")
                && self.items.get(label) == Some(&Item::Label(to))
                && let Arg::If(condition) = op.args[0]
            {
                self.items[i] = Item::Op(Insn::new("ret", vec![Arg::If(inverse(condition))]));
                self.items[over] = Item::Note(String::new());
                continue;
            }
            let is_dec_b = |item: &Item| matches!(item, Item::Op(op) if op.op == "dec" && op.args == [Arg::R(R8(1))]);
            if op.args[0] == Arg::If("nz")
                && i > 0
                && is_dec_b(&self.items[i - 1])
                && live.regs[i] & FZ == 0
            {
                self.items[i] = Item::Op(Insn::new("djnz", vec![Arg::To(to)]));
                self.items[i - 1] = Item::Note(String::new());
            }
        }
        // a counter that stays in memory
        for i in 2..self.items.len() {
            if let [Item::Op(load), Item::Op(step), Item::Op(store)] = &self.items[i - 2..=i]
                && matches!(step.op, "inc" | "dec")
                && step.args == [Arg::R(R8::A)]
                && load.op == "ld"
                && load.args[0] == Arg::R(R8::A)
                && load.args[1].is_memory()
                && store.op == "ld"
                && store.args == [load.args[1].clone(), R8::A.into()]
                && live.regs[i] & (A | H | L) == 0
            {
                let step = Insn::new(step.op, vec![load.args[1].clone()]);
                self.items[i - 2] = Item::Op(step);
                self.items[i - 1] = Item::Note(String::new());
                self.items[i] = Item::Note(String::new());
            }
        }
        self.remove_labels();
        self.items
            .retain(|i| !matches!(i, Item::Note(text) if text.is_empty()));
    }
}

/// The registers that give or receive the bytes of the variable
fn other_bytes(op: &Insn, mask: u8) -> [Option<R8>; 2] {
    if op.op != "ld" {
        return [None, None];
    }
    let other = op
        .args
        .iter()
        .find(|a| !matches!(a, Arg::Var(..)))
        .expect("a register");
    match other {
        Arg::R(r) if mask == 2 => [None, Some(*r)],
        Arg::R(r) => [Some(*r), None],
        Arg::P(p) => [Some(p.low()), Some(p.high())],
        _ => [None, None]
    }
}

// ---------------------------------------------------------------- values

/// What is in a byte
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Value {
    Number(u8),
    /// A byte of an address
    Low(String),
    High(String),
    /// A byte of a word, see [`Values::words`], after an addition
    Moved {
        word: usize,
        by: i16,
        high: bool
    },
    /// Something else, that has this number
    Unknown(usize)
}

#[derive(Default)]
struct Values {
    regs: [Option<Value>; 7],
    bytes: HashMap<(usize, u8), Value>,
    /// The byte the zero and sign flags are about
    tested: Option<Value>,
    /// The carry is 0
    no_carry: bool,
    /// A copy, and the register it comes from
    copies: [Option<R8>; 7],
    stack: Vec<[Option<Value>; 2]>,
    /// The [`Variable::home`] of each variable
    homes: Vec<usize>,
    /// Those something was added to: their high byte, and their low one
    words: Vec<[Value; 2]>,
    count: usize
}

/// Both bytes of an immediate word, the lowest first
fn immediate(text: &str) -> [Value; 2] {
    match text.parse::<i32>() {
        Ok(n) => [Value::Number(n as u8), Value::Number((n >> 8) as u8)],
        Err(_) => [Value::Low(text.to_owned()), Value::High(text.to_owned())]
    }
}

fn immediate_byte(text: &str) -> Option<Value> {
    if let Some(address) = text.strip_prefix("high(") {
        return Some(Value::High(address.trim_end_matches(')').to_owned()));
    }
    text.parse::<i32>().ok().map(|n| Value::Number(n as u8))
}

impl Values {
    fn forget(&mut self) {
        *self = Self {
            count: self.count,
            homes: std::mem::take(&mut self.homes),
            ..Default::default()
        };
    }

    fn new_value(&mut self) -> Value {
        self.count += 1;
        Value::Unknown(self.count)
    }

    fn reg(&mut self, r: R8) -> Value {
        if let Some(value) = &self.regs[r.index()] {
            return value.clone();
        }
        let value = self.new_value();
        self.regs[r.index()] = Some(value.clone());
        value
    }

    fn byte(&mut self, var: usize, byte: u8) -> Value {
        if let Some(value) = self.bytes.get(&(var, byte)) {
            return value.clone();
        }
        let value = self.new_value();
        self.bytes.insert((var, byte), value.clone());
        value
    }

    fn set(&mut self, r: R8, value: Option<Value>) {
        self.regs[r.index()] = value;
        self.copies[r.index()] = None;
        for copy in &mut self.copies {
            if *copy == Some(r) {
                *copy = None;
            }
        }
    }

    /// A word, from its high byte and its low one, and what was added to it
    fn word(&mut self, bytes: [Value; 2]) -> (usize, i16) {
        if let [
            Value::Moved {
                word,
                by,
                high: true
            },
            low
        ] = &bytes
            && *low
                == (Value::Moved {
                    word: *word,
                    by: *by,
                    high: false
                })
        {
            return (*word, *by);
        }
        let word = self.words.iter().position(|w| *w == bytes);
        let word = word.unwrap_or_else(|| {
            self.words.push(bytes);
            self.words.len() - 1
        });
        (word, 0)
    }

    fn word_of(&mut self, p: Pair) -> (usize, i16) {
        let bytes = [self.reg(p.high()), self.reg(p.low())];
        self.word(bytes)
    }

    fn add(&mut self, p: Pair, n: i16) {
        let (word, by) = self.word_of(p);
        let by = by.wrapping_add(n);
        let [high, low] = match &self.words[word] {
            [Value::Number(high), Value::Number(low)] => {
                u16::from_be_bytes([*high, *low])
                    .wrapping_add(by as u16)
                    .to_be_bytes()
                    .map(Value::Number)
            },
            original if by == 0 => original.clone(),
            _ => [true, false].map(|high| Value::Moved { word, by, high })
        };
        self.set(p.high(), Some(high));
        self.set(p.low(), Some(low));
    }

    /// Those that have the same place in memory lose their value
    fn store(&mut self, var: usize, byte: u8, value: Value) {
        let homes = &self.homes;
        self.bytes
            .retain(|(other, b), _| *b != byte || homes[*other] != homes[var]);
        self.bytes.insert((var, byte), value);
    }

    /// The bytes a `ld` gives, the lowest first. The second one is for the pairs.
    fn loaded(&mut self, op: &Insn) -> [Option<Value>; 2] {
        let is_pair = op.args.iter().any(|a| matches!(a, Arg::P(_)));
        match &op.args[1] {
            Arg::R(r) => [Some(self.reg(*r)), None],
            Arg::P(p) if p.has_halves() => [Some(self.reg(p.low())), Some(self.reg(p.high()))],
            Arg::Imm(text) if is_pair => immediate(text).map(Some),
            Arg::Imm(text) => [immediate_byte(text), None],
            Arg::Var(v, _) if is_pair => [Some(self.byte(*v, 0)), Some(self.byte(*v, 1))],
            Arg::Var(v, offset) => [Some(self.byte(*v, *offset)), None],
            _ => [None, None]
        }
    }

    /// Whether everything is already as the instruction would leave it. `needed` are
    /// the registers used after.
    fn is_useless(&mut self, op: &Insn, needed: Regs) -> bool {
        if op.keep {
            return false;
        }
        match (op.op, op.args.as_slice()) {
            ("ld", [to, _]) => {
                let [low, high] = self.loaded(op);
                let Some(low) = low
                else {
                    return false;
                };
                match to {
                    Arg::R(r) => self.regs[r.index()].as_ref() == Some(&low),
                    Arg::P(p) if p.has_halves() => {
                        self.regs[p.low().index()].as_ref() == Some(&low)
                            && high.is_some()
                            && self.regs[p.high().index()] == high
                    },
                    Arg::Var(v, offset) => {
                        match high {
                            Some(high) => {
                                self.bytes.get(&(*v, 0)) == Some(&low)
                                    && self.bytes.get(&(*v, 1)) == Some(&high)
                            },
                            None => self.bytes.get(&(*v, *offset)) == Some(&low)
                        }
                    },
                    _ => false
                }
            },
            // the flags are already about A
            ("or" | "and", [Arg::R(R8::A)]) => {
                let tested = self.tested.is_some() && self.tested == self.regs[0];
                (needed & FC == 0 || self.no_carry) && (needed & FZ == 0 || tested)
            },
            ("xor", [Arg::R(R8::A)]) => {
                needed & FLAGS == 0 && self.regs[0] == Some(Value::Number(0))
            },
            _ => false
        }
    }

    /// Operands that are copies of a register: use it
    fn better_operands(&self, op: &Insn) -> Option<Insn> {
        let original = |r: R8| self.copies[r.index()];
        let pair = |p: Pair| {
            if !p.has_halves() {
                return None;
            }
            let (high, low) = (original(p.high())?, original(p.low())?);
            [Pair::BC, Pair::DE, Pair::HL]
                .into_iter()
                .find(|o| o.high() == high && o.low() == low)
        };
        let mut new = op.clone();
        match (op.op, op.args.as_slice()) {
            ("ld", [Arg::R(_) | Arg::Ind(Pair::HL), Arg::R(r)]) => {
                new.args[1] = original(*r)?.into();
            },
            ("out", [_, Arg::R(r)]) => new.args[1] = original(*r)?.into(),
            ("ld", [Arg::R(R8::A), Arg::Ind(p)]) => new.args[1] = Arg::Ind(pair(*p)?),
            ("ld", [Arg::Mem(_), Arg::P(p)]) if *p != Pair::HL => {
                new.args[1] = pair(*p)?.into();
            },
            ("ld", [Arg::Ind(p), Arg::R(R8::A)]) => new.args[0] = Arg::Ind(pair(*p)?),
            ("add" | "sbc", [Arg::P(Pair::HL), Arg::P(p)]) if *p != Pair::HL => {
                new.args[1] = pair(*p)?.into();
            },
            ("sub" | "and" | "or" | "xor" | "cp", [Arg::R(r)]) if *r != R8::A => {
                new.args[0] = original(*r)?.into();
            },
            ("add" | "sbc", [Arg::R(R8::A), Arg::R(r)]) if *r != R8::A => {
                let from = original(*r)?;
                if op.op == "sbc" && from == R8::A {
                    return None;
                }
                new.args[1] = from.into();
            },
            _ => return None
        }
        // `or a` and the others with A have another meaning
        if matches!(new.op, "sub" | "xor" | "and" | "or" | "cp") && new.args[0] == Arg::R(R8::A) {
            return None;
        }
        (new != *op).then_some(new)
    }

    /// The same bytes, from the registers that have them
    fn take_from_registers(&mut self, op: &Insn) -> Option<Vec<Insn>> {
        if op.keep || op.op != "ld" || !matches!(op.args[1], Arg::Var(..) | Arg::Imm(_)) {
            return None;
        }
        let loaded = self.loaded(op);
        let holder = |value: &Option<Value>, except: &[R8]| {
            let value = value.as_ref()?;
            (0..7)
                .map(R8)
                .find(|r| !except.contains(r) && self.regs[r.index()].as_ref() == Some(value))
        };
        match &op.args[0] {
            Arg::R(r) => Some(vec![Insn::ld(*r, holder(&loaded[0], &[*r])?)]),
            Arg::P(p) if p.has_halves() => {
                let (high, low) = (p.high(), p.low());
                let same = |r: R8, value: &Option<Value>| {
                    value.is_some() && self.regs[r.index()] == *value
                };
                let one = |r: R8, value: &Option<Value>| {
                    match holder(value, &[high, low]) {
                        Some(from) => Some(Insn::ld(r, from)),
                        None => {
                            match value {
                                Some(Value::Number(n)) => {
                                    Some(Insn::ld(r, Arg::Imm(n.to_string())))
                                },
                                _ => None
                            }
                        },
                    }
                };
                if same(high, &loaded[1]) {
                    return Some(vec![one(low, &loaded[0])?]);
                }
                if same(low, &loaded[0]) {
                    return Some(vec![one(high, &loaded[1])?]);
                }
                Some(vec![
                    Insn::ld(high, holder(&loaded[1], &[high, low])?),
                    Insn::ld(low, holder(&loaded[0], &[high, low])?),
                ])
            },
            _ => None
        }
    }

    fn execute(&mut self, op: &Insn) {
        let (_, writes) = op.effects();
        if writes & FC != 0 {
            self.no_carry = matches!(op.op, "and" | "or" | "xor");
        }
        match (op.op, op.args.as_slice()) {
            ("ld", [to, from]) => {
                let [low, high] = self.loaded(op);
                let through_hl = op.through_hl();
                if through_hl {
                    self.set(R8(5), None);
                    self.set(R8(6), None);
                }
                match to {
                    Arg::R(r) => {
                        let low = low.or_else(|| Some(self.new_value()));
                        self.set(*r, low);
                        if let Arg::R(from) = from {
                            let origin = self.copies[from.index()].unwrap_or(*from);
                            self.copies[r.index()] = (origin != *r).then_some(origin);
                        }
                    },
                    Arg::P(p) if p.has_halves() => {
                        self.set(p.low(), low);
                        self.set(p.high(), high);
                    },
                    Arg::Var(v, offset) => {
                        let low = low.unwrap_or_else(|| self.new_value());
                        self.store(*v, *offset, low);
                        if matches!(from, Arg::P(_)) {
                            let high = high.unwrap_or_else(|| self.new_value());
                            self.store(*v, 1, high);
                        }
                    },
                    _ => {}
                }
                return;
            },
            ("inc" | "dec", [Arg::P(p)]) if p.has_halves() => {
                self.add(*p, if op.op == "inc" { 1 } else { -1 });
                return;
            },
            ("add", [Arg::P(Pair::HL), Arg::P(p)])
                if let (Some(Value::Number(high)), Some(Value::Number(low))) =
                    (&self.regs[p.high().index()], &self.regs[p.low().index()]) =>
            {
                self.add(Pair::HL, i16::from_be_bytes([*high, *low]));
                return;
            },
            ("ex", _) => {
                for (a, b) in [(3, 5), (4, 6)] {
                    let (x, y) = (self.reg(R8(a)), self.reg(R8(b)));
                    self.set(R8(a), Some(y));
                    self.set(R8(b), Some(x));
                }
                return;
            },
            ("push", [Arg::P(p)]) => {
                let halves = match p {
                    Pair::AF => [Some(self.reg(R8::A)), None],
                    p if p.has_halves() => [Some(self.reg(p.high())), Some(self.reg(p.low()))],
                    _ => [None, None]
                };
                self.stack.push(halves);
                return;
            },
            ("pop", [Arg::P(p)]) => {
                let [high, low] = self.stack.pop().unwrap_or_default();
                match p {
                    Pair::AF => {
                        self.set(R8::A, high);
                        self.tested = None;
                    },
                    p if p.has_halves() => {
                        self.set(p.high(), high);
                        self.set(p.low(), low);
                    },
                    _ => {}
                }
                return;
            },
            ("xor" | "sub", [Arg::R(R8::A)]) => {
                self.set(R8::A, Some(Value::Number(0)));
                self.tested = Some(Value::Number(0));
                return;
            },
            ("or" | "and", [Arg::R(R8::A)]) => {
                self.tested = Some(self.reg(R8::A));
                return;
            },
            _ => {}
        }
        for r in (0..7).map(R8) {
            if writes & r.bit() != 0 {
                self.set(r, None);
            }
        }
        if writes & FZ != 0 {
            self.tested = None;
            let about = match (op.op, op.args.as_slice()) {
                ("inc" | "dec", [Arg::R(r)]) => Some(*r),
                ("sla" | "sra" | "srl" | "rr", [Arg::R(r)]) => Some(*r),
                ("add" | "sbc", [Arg::R(r), _]) => Some(*r),
                ("sub" | "and" | "or" | "xor", _) | ("neg", _) => Some(R8::A),
                _ => None
            };
            if let Some(r) = about {
                self.tested = Some(self.reg(r));
            }
        }
    }
}

// --------------------------------------------------------------- rewrites

/// The instructions of a window
struct Window<'a> {
    ops: Vec<(usize, &'a Insn)>
}

fn r(op: &Insn, i: usize) -> Option<R8> {
    match op.args.get(i) {
        Some(Arg::R(r)) => Some(*r),
        _ => None
    }
}

/// `ld r,r'`
fn copy(op: &Insn) -> Option<(R8, R8)> {
    (op.op == "ld").then(|| Some((r(op, 0)?, r(op, 1)?)))?
}

/// A pair copied to another by its halves, in any order
fn pair_copy(a: &Insn, b: &Insn) -> Option<(Pair, Pair)> {
    let (a, b) = (copy(a)?, copy(b)?);
    for to in [Pair::BC, Pair::DE, Pair::HL] {
        for from in [Pair::BC, Pair::DE, Pair::HL] {
            let (high, low) = ((to.high(), from.high()), (to.low(), from.low()));
            if to != from && ((a, b) == (high, low) || (a, b) == (low, high)) {
                return Some((to, from));
            }
        }
    }
    None
}

fn on_pair(op: &Insn, name: &str) -> Option<Pair> {
    match op.args.first() {
        Some(Arg::P(p)) if op.op == name => Some(*p),
        _ => None
    }
}

fn copies(to: Pair, from: Pair) -> [Insn; 2] {
    [
        Insn::ld(to.high(), from.high()),
        Insn::ld(to.low(), from.low())
    ]
}

impl Optimiser {
    /// Replace some sequences by shorter ones
    fn rewrite(&mut self, late: bool) -> bool {
        let live = self.liveness();
        let mut changed = false;
        let mut i = 0;
        while i < self.items.len() {
            let mut window = Window { ops: Vec::new() };
            for (j, item) in self.items.iter().enumerate().skip(i) {
                match item {
                    Item::Op(op) => {
                        window.ops.push((j, op));
                        if window.ops.len() == 10 {
                            break;
                        }
                    },
                    // only a comment can be there
                    Item::Note(_) => {
                        if window.ops.is_empty() {
                            break;
                        }
                    },
                    _ => break
                }
            }
            if let Some((count, new)) = window.better(&live, late) {
                let places: Vec<usize> = window.ops[..count].iter().map(|(j, _)| *j).collect();
                debug_assert!(new.len() <= count);
                let mut new = new.into_iter();
                for place in &places {
                    self.items[*place] = match new.next() {
                        Some(insn) => Item::Op(insn),
                        None => Item::Note(String::new())
                    };
                }
                changed = true;
                i = places.last().unwrap() + 1;
            }
            else {
                i += 1;
            }
        }
        changed
    }
}

impl Window<'_> {
    /// How many instructions to replace, and by what: never by more
    fn better(&self, live: &Liveness, late: bool) -> Option<(usize, Vec<Insn>)> {
        let op = |i: usize| self.ops.get(i).map(|(_, op)| *op);
        // not needed after the first `n` instructions
        let dead = |regs: Regs, n: usize| live.regs[self.ops[n - 1].0] & regs == 0;
        let first = op(0)?;
        let second = op(1)?;
        if first.keep || second.keep {
            return None;
        }

        // read again what has just been written
        if first.op == "ld"
            && second.op == "ld"
            && matches!(first.args[0], Arg::Mem(_))
            && matches!(first.args[1], Arg::R(_) | Arg::P(_))
            && first.args[0] == second.args[1]
            && first.args[1] == second.args[0]
        {
            return Some((2, vec![first.clone()]));
        }

        // x = *p++, and *p++ = x, as the front end writes them
        if let (Some(third), Some(fourth), Some(fifth)) = (op(2), op(3), op(4))
            && let ("ld", [Arg::P(Pair::HL), Arg::Var(p, 0)]) = (first.op, first.args.as_slice())
            && let ("ld", [Arg::Var(t, 0), Arg::P(Pair::HL)]) = (second.op, second.args.as_slice())
            && matches!(
                on_pair(third, "inc").or(on_pair(third, "dec")),
                Some(Pair::HL)
            )
            && let ("ld", [Arg::Var(q, 0), Arg::P(Pair::HL)]) = (fourth.op, fourth.args.as_slice())
            && let ("ld", [Arg::P(Pair::HL), Arg::Var(u, 0)]) = (fifth.op, fifth.args.as_slice())
            && p == q
            && t == u
            && p != t
        {
            let forgotten = |n: usize| live.mask(self.ops[n - 1].0, *t) == 0;
            let uses_hl = |op: &Insn| {
                op.op == "ld"
                    && match op.args.as_slice() {
                        [Arg::R(r), Arg::Ind(Pair::HL)] => r.bit() & (H | L) == 0,
                        [Arg::Ind(Pair::HL), Arg::R(r)] => r.bit() & (H | L) == 0,
                        [Arg::Ind(Pair::HL), Arg::Imm(_)] => true,
                        _ => false
                    }
            };
            let result = |between: Option<&Insn>, access: &Insn| {
                let mut new = vec![first.clone()];
                new.extend(between.cloned());
                new.extend([access.clone(), third.clone(), fourth.clone()]);
                new
            };
            if let Some(access) = op(5)
                && uses_hl(access)
                && dead(H | L, 6)
                && forgotten(6)
            {
                return Some((6, result(None, access)));
            }
            if let (Some(between), Some(access)) = (op(5), op(6))
                && uses_hl(access)
                && between.op == "ld"
                && r(between, 0) == Some(R8::A)
                && between.effects().0 & (H | L) == 0
                // it is the variable that changes
                && between.variable().is_none_or(|(v, ..)| v != *p && v != *t)
                && dead(H | L, 7)
                && forgotten(7)
            {
                return Some((7, result(Some(between), access)));
            }
            if forgotten(5) {
                let back = if third.op == "inc" { "dec" } else { "inc" };
                return Some((
                    5,
                    vec![
                        first.clone(),
                        third.clone(),
                        fourth.clone(),
                        Insn::new(back, vec![Pair::HL.into()]),
                    ]
                ));
            }
        }

        // n--, the old value being used
        if let (Some(third), Some(fourth), Some((home, R8::A))) =
            (op(2), op(3), op(2).and_then(copy))
            && let Some((kept, R8::A)) = copy(first)
            && matches!(second.op, "inc" | "dec")
            && r(second, 0) == Some(R8::A)
            && copy(fourth) == Some((R8::A, kept))
            && home != kept
            && dead(kept.bit(), 4)
        {
            debug_assert!(third.op == "ld");
            return Some((
                4,
                vec![
                    Insn::ld(home, R8::A),
                    Insn::new(second.op, vec![home.into()]),
                ]
            ));
        }

        // the same when it stays in memory
        if let (Some(third), Some(fourth)) = (op(2), op(3))
            && let Some((kept, R8::A)) = copy(first)
            && matches!(second.op, "inc" | "dec")
            && r(second, 0) == Some(R8::A)
            && third.op == "ld"
            && third.args[0].is_memory()
            && third.args[1] == Arg::R(R8::A)
            && copy(fourth) == Some((R8::A, kept))
            && dead(kept.bit() | FZ, 4)
        {
            let back = if second.op == "inc" { "dec" } else { "inc" };
            return Some((
                4,
                vec![
                    second.clone(),
                    third.clone(),
                    Insn::new(back, vec![R8::A.into()]),
                ]
            ));
        }

        // a constant through HL
        if let (Some(third), Some(Arg::Imm(_))) = (op(2), first.args.get(1))
            && first.op == "ld"
            && first.args[0] == Arg::P(Pair::HL)
            && let Some((to, Pair::HL)) = pair_copy(second, third)
            && dead(H | L, 3)
        {
            return Some((1 + 2, vec![Insn::ld(to, first.args[1].clone())]));
        }

        // through a register for nothing
        if let ("ld", Some(through)) = (first.op, r(first, 0))
            && matches!(first.args[1], Arg::R(_) | Arg::Imm(_) | Arg::Ind(Pair::HL))
            && second.op == "ld"
            && second.args[1] == Arg::R(through)
            && second.args[0] != Arg::R(through)
            && dead(through.bit(), 2)
        {
            let to_register = second.args[0].is_reg();
            let to_hl = second.args[0] == Arg::Ind(Pair::HL) && through.bit() & (H | L) == 0;
            if to_register || (to_hl && !matches!(first.args[1], Arg::Ind(_))) {
                let new = Insn::new("ld", vec![second.args[0].clone(), first.args[1].clone()]);
                return Some((2, vec![new]));
            }
        }

        // `ld c,a`, `ld a,b`, `xor c`: the order of the operands does not matter
        let commuted = |i: usize| {
            let (kept, load, computation) = (op(i)?, op(i + 1)?, op(i + 2)?);
            let (kept, _) = copy(kept).filter(|(_, from)| *from == R8::A)?;
            let other = load.args.get(1)?;
            let possible = load.op == "ld"
                && !load.keep
                && r(load, 0) == Some(R8::A)
                && matches!(other, Arg::R(_) | Arg::Imm(_) | Arg::Ind(Pair::HL))
                && other.bits() & (kept.bit() | A) == 0
                && matches!(computation.op, "add" | "and" | "or" | "xor")
                && computation.args.last() == Some(&Arg::R(kept))
                && dead(kept.bit(), i + 3);
            let mut new = computation.clone();
            *new.args.last_mut()? = other.clone();
            possible.then_some(new)
        };
        // the same with something else between
        if let ("ld", Some(through), Some(third)) = (first.op, r(first, 0), op(2))
            && matches!(first.args[1], Arg::R(_) | Arg::Imm(_) | Arg::Ind(Pair::HL))
            && let Some((to, from)) = copy(third)
            && from == through
            && to != through
            && second.target().is_none()
            && !matches!(second.op, "call" | "ret")
            && let (reads, writes) = second.effects()
            && (reads | writes) & (to.bit() | through.bit()) == 0
            && dead(through.bit(), 3)
            // A is better there
            && commuted(2).is_none()
        {
            return Some((3, vec![Insn::ld(to, first.args[1].clone()), second.clone()]));
        }

        if let Some(insn) = commuted(0) {
            return Some((3, vec![insn]));
        }

        // `while (n--)`: the old value is tested, and `dec` on a pair leaves the flags
        if let (Some(pair), Some(a), Some(b), Some(back), Some(high), Some(low)) = (
            on_pair(first, "dec").or(on_pair(first, "inc")),
            op(1),
            op(2),
            op(3),
            op(4),
            op(5)
        ) && pair_copy(a, b) == Some((Pair::HL, pair))
            && on_pair(back, if first.op == "dec" { "inc" } else { "dec" }) == Some(Pair::HL)
            && copy(high) == Some((R8::A, R8(5)))
            && low.op == "or"
            && r(low, 0) == Some(R8(6))
            && dead(H | L, 6)
        {
            return Some((
                6,
                vec![
                    Insn::ld(R8::A, pair.high()),
                    Insn::new("or", vec![pair.low().into()]),
                    first.clone(),
                ]
            ));
        }

        // *p++ where p is in BC or DE
        if let (Some(pair), Some(a), Some(b), Some(back), Some(access)) = (
            on_pair(first, "dec").or(on_pair(first, "inc")),
            op(1),
            op(2),
            op(3),
            op(4)
        ) && pair_copy(a, b) == Some((Pair::HL, pair))
            && on_pair(back, if first.op == "dec" { "inc" } else { "dec" }) == Some(Pair::HL)
            && dead(H | L, 5)
            && access.op == "ld"
            && matches!(
                access.args.as_slice(),
                [Arg::Ind(Pair::HL), Arg::R(R8::A)] | [Arg::R(R8::A), Arg::Ind(Pair::HL)]
            )
        {
            let mut access = access.clone();
            for arg in &mut access.args {
                if *arg == Arg::Ind(Pair::HL) {
                    *arg = Arg::Ind(pair);
                }
            }
            return Some((5, vec![access, first.clone()]));
        }

        // a counter that is in a register
        if let (Some((R8::A, from)), Some(third)) = (copy(first), op(2))
            && matches!(second.op, "inc" | "dec")
            && r(second, 0) == Some(R8::A)
            && copy(third) == Some((from, R8::A))
        {
            let mut new = vec![Insn::new(second.op, vec![from.into()])];
            if !dead(A, 3) {
                new.push(Insn::ld(R8::A, from));
            }
            return Some((3, new));
        }
        // the same, with something that uses neither of them between
        if let (Some((R8::A, from)), Some(third), Some(fourth)) = (copy(first), op(2), op(3))
            && matches!(third.op, "inc" | "dec")
            && r(third, 0) == Some(R8::A)
            && copy(fourth) == Some((from, R8::A))
            && second.target().is_none()
            && !matches!(second.op, "call" | "ret")
            && let (reads, writes) = second.effects()
            && (reads | writes) & A == 0
            && writes & from.bit() == 0
        {
            let step = Insn::new(third.op, vec![from.into()]);
            let mut new = vec![second.clone(), step];
            if !dead(A, 4) {
                new.push(first.clone());
            }
            return Some((4, new));
        }
        // 2 or 3 steps are faster than an addition
        if let (Some((R8::A, from)), Some(third)) = (copy(first), op(2))
            && second.op == "add"
            && let [Arg::R(R8::A), Arg::Imm(n)] = second.args.as_slice()
            && let Ok(n) = n.parse::<u8>()
            && matches!(n as i8, -3..=-2 | 2..=3)
            && copy(third) == Some((from, R8::A))
            && dead(A | FLAGS, 3)
        {
            let n = n as i8;
            let step = Insn::new(if n > 0 { "inc" } else { "dec" }, vec![from.into()]);
            return Some((3, vec![step; n.unsigned_abs() as usize]));
        }
        let parity = |i: usize| {
            let (load, and, jump) = (op(i)?, op(i + 1)?, op(i + 2)?);
            let (_, from) = copy(load).filter(|(to, _)| *to == R8::A)?;
            let Some(Arg::Imm(mask)) = and.args.first().filter(|_| and.op == "and")
            else {
                return None;
            };
            let mask = mask.parse::<u8>().ok().filter(|m| m.is_power_of_two())?;
            let condition = match jump.args.first() {
                Some(Arg::If(c @ ("z" | "nz"))) if jump.op == "jp" => *c,
                _ => return None
            };
            dead(A | FLAGS, i + 3).then_some((from, mask, condition, jump))
        };
        // half of a byte, then its parity, which is already in the carry
        if late
            && let (Some((R8::A, from)), Some(third)) = (copy(first), op(2))
            && second.op == "srl"
            && r(second, 0) == Some(R8::A)
            && let Some((to, R8::A)) = copy(third)
            && to != from
            && let Some((tested, 1, condition, jump)) = parity(3)
            && tested == from
        {
            let mut jump = jump.clone();
            jump.args[0] = Arg::If(if condition == "z" { "nc" } else { "c" });
            return Some((6, vec![first.clone(), second.clone(), third.clone(), jump]));
        }
        // the same when the copy was made before
        if late
            && let Some((from, R8::A)) = copy(first)
            && let Some(half) = (1..self.ops.len()).find(|i| {
                let (_, writes) = self.ops[*i].1.effects();
                writes & (A | from.bit()) != 0 || self.ops[*i].1.target().is_some()
            })
            && self.ops[half].1.op == "srl"
            && r(self.ops[half].1, 0) == Some(R8::A)
            && let Some((to, R8::A)) = op(half + 1).and_then(copy)
            && to != from
        {
            // what is between keeps the carry and the copy
            let test = (half + 2..self.ops.len())
                .find(|i| {
                    let op = self.ops[*i].1;
                    op.op == "bit"
                        || copy(op) == Some((R8::A, from))
                        || op.target().is_some()
                        || op.effects().1 & (FC | from.bit()) != 0
                })
                .unwrap_or(self.ops.len());
            let (found, end) = match (parity(test), op(test), op(test + 1)) {
                (Some((tested, 1, condition, jump)), ..) if tested == from => {
                    (Some((condition, jump)), test + 3)
                },
                (_, Some(bit), Some(jump))
                    if *bit == Insn::new("bit", vec![Arg::Imm("0".into()), from.into()])
                        && dead(FLAGS, test + 2) =>
                {
                    let condition = match jump.args.first() {
                        Some(Arg::If(c @ ("z" | "nz"))) if jump.op == "jp" => Some(*c),
                        _ => None
                    };
                    (condition.map(|c| (c, jump)), test + 2)
                },
                _ => (None, 0)
            };
            if let Some((condition, jump)) = found {
                let mut jump = jump.clone();
                jump.args[0] = Arg::If(if condition == "z" { "nc" } else { "c" });
                let before = self.ops[..test].iter().map(|(_, op)| (*op).clone());
                return Some((end, before.chain([jump]).collect()));
            }
        }
        // one bit of a register
        if late && let Some((from, mask, _, jump)) = parity(0) {
            let bit = Arg::Imm(mask.trailing_zeros().to_string());
            return Some((
                3,
                vec![Insn::new("bit", vec![bit, from.into()]), jump.clone()]
            ));
        }
        if let Some((to, from)) = pair_copy(first, second) {
            // the same for a pair, that may be used before
            let adapt = |between: &Insn| {
                let (reads, writes) = between.effects();
                let pointer = Arg::Ind(to);
                let mut between = between.clone();
                if between.target().is_some()
                    || matches!(between.op, "call" | "ret" | "push" | "pop" | "ldi" | "ldir")
                    || (writes & (to.bits() | from.bits())) != 0
                {
                    return None;
                }
                if reads & to.bits() == 0 {
                    return Some(between);
                }
                let through_a = between.op == "ld"
                    && between.args.contains(&pointer)
                    && between.args.contains(&Arg::R(R8::A));
                let arg = between.args.iter_mut().find(|a| **a == pointer)?;
                *arg = Arg::Ind(from);
                through_a.then_some(between)
            };
            let between: Vec<Insn> = (2..4).map_while(|i| op(i).and_then(adapt)).collect();
            let start = 2 + between.len();
            let mut n = start;
            while let Some(op) = op(n)
                && matches!(on_pair(op, "inc").or(on_pair(op, "dec")), Some(p) if p == to)
            {
                n += 1;
            }
            if n > start
                && let (Some(a), Some(b)) = (op(n), op(n + 1))
                && pair_copy(a, b) == Some((from, to))
            {
                let mut new = between;
                new.extend((start..n).map(|i| Insn::new(op(i).unwrap().op, vec![from.into()])));
                if !dead(to.bits(), n + 2) {
                    new.extend(copies(to, from));
                }
                return Some((n + 2, new));
            }
            if let Some(third) = op(2)
                && to == Pair::DE
                && from != Pair::DE
                && third.op == "add"
                && third.args == [Arg::P(Pair::HL), Arg::P(Pair::DE)]
                && dead(D | E, 3)
            {
                return Some((
                    3,
                    vec![Insn::new("add", vec![Pair::HL.into(), from.into()])]
                ));
            }
            // the other one is loaded, and the order does not matter
            if let (Some(third), Some(fourth)) = (op(2), op(3))
                && to == Pair::HL
                && third.op == "ld"
                && third.args[0] == Arg::P(Pair::DE)
                && matches!(third.args[1], Arg::Imm(_) | Arg::Mem(_) | Arg::Var(..))
                && from != Pair::DE
                && fourth.op == "add"
                && fourth.args == [Arg::P(Pair::HL), Arg::P(Pair::DE)]
                && !third.keep
                && dead(D | E, 4)
            {
                return Some((
                    4,
                    vec![
                        Insn::ld(Pair::HL, third.args[1].clone()),
                        Insn::new("add", vec![Pair::HL.into(), from.into()]),
                    ]
                ));
            }
            if late
                && matches!((to, from), (Pair::HL, Pair::DE) | (Pair::DE, Pair::HL))
                && dead(from.bits(), 2)
            {
                return Some((
                    2,
                    vec![Insn::new("ex", vec![Pair::DE.into(), Pair::HL.into()])]
                ));
            }
        }
        None
    }
}

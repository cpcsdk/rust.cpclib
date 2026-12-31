//! LZ4 blocks, as small as the format allows: the bytes are crunched once and decrunched many times.
//!
//! The longest match is looked for at every byte, then the cheapest way through them.

/// How far a match reaches.
const WINDOW: usize = 0xFFFF;
const SHORTEST: usize = 4;
/// A block ends with literals: no match starts in the last 12 bytes, nor covers the last 5.
const NO_START: usize = 12;
const NO_COVER: usize = 5;
/// How many earlier places are looked at for a match.
const ATTEMPTS: usize = 1024;
/// A match this long is taken whole, without looking for a better one.
const LONG: usize = 512;

/// The bytes a length takes after the token.
fn extended(length: usize) -> u32 {
    if length < 15 {
        0
    }
    else {
        ((length - 15) / 255 + 1) as u32
    }
}

/// `data` as one raw block of the format, of any length: what `lz4_docent.asm` decrunches (it has no
/// frame, and does not say its size).
pub fn compress(data: &[u8]) -> Vec<u8> {
    let matches = longest_matches(data);
    // from the end: the cost of what is left, and the length of the match to take (0: a literal)
    let mut cost = vec![0u32; data.len() + 1];
    let mut taken = vec![0usize; data.len() + 1];
    let mut literals = 0usize;
    for at in (0..data.len()).rev() {
        let run = literals + 1;
        cost[at] = cost[at + 1] + 1 + extended(run) - extended(literals);
        let (longest, _) = matches[at];
        // (a match shorter than the longest may leave a better one after it)
        let first = if longest >= LONG { longest } else { SHORTEST };
        for length in first..=longest {
            let with = cost[at + length] + 3 + extended(length - SHORTEST);
            if with <= cost[at] {
                cost[at] = with;
                taken[at] = length;
            }
        }
        literals = if taken[at] == 0 { run } else { 0 };
    }

    let mut out = Vec::with_capacity(cost[0] as usize + 1);
    let (mut at, mut from) = (0, 0);
    while at < data.len() {
        let length = taken[at];
        if length == 0 {
            at += 1;
            continue;
        }
        sequence(&mut out, &data[from..at], Some((length, matches[at].1)));
        at += length;
        from = at;
    }
    sequence(&mut out, &data[from..], None);
    out
}

/// Writes literals, then the match `(length, distance)`.
fn sequence(out: &mut Vec<u8>, literals: &[u8], copy: Option<(usize, u16)>) {
    let length = copy.map_or(0, |(length, _)| length - SHORTEST);
    out.push((literals.len().min(15) << 4 | length.min(15)) as u8);
    extend(out, literals.len());
    out.extend(literals);
    if let Some((_, distance)) = copy {
        out.extend(distance.to_le_bytes());
        extend(out, length);
    }
}

fn extend(out: &mut Vec<u8>, length: usize) {
    if length >= 15 {
        let rest = length - 15;
        out.extend(std::iter::repeat_n(255, rest / 255));
        out.push((rest % 255) as u8);
    }
}

/// The longest match of each byte, and its distance; a length of 0 when there is none.
fn longest_matches(data: &[u8]) -> Vec<(usize, u16)> {
    let mut found = vec![(0, 0); data.len()];
    if data.len() <= NO_START {
        return found;
    }
    let end = data.len() - NO_COVER;
    // the last place of each hash, then for each place the one before it (each plus one)
    let mut last = vec![0u32; 1 << 16];
    let mut before = vec![0u32; data.len()];
    for at in 0..data.len() - NO_START {
        // the match of the byte before goes on
        let mut best = match at.checked_sub(1).map(|previous| found[previous]) {
            Some((length, distance)) if length > SHORTEST => (length - 1, distance),
            _ => (0, 0)
        };
        let word = u32::from_le_bytes(data[at..at + 4].try_into().expect("four bytes"));
        let hash = (word.wrapping_mul(2_654_435_761) >> 16) as usize;
        let mut other = last[hash];
        before[at] = other;
        last[hash] = at as u32 + 1;
        for _ in 0..ATTEMPTS {
            let Some(place) = (other as usize)
                .checked_sub(1)
                .filter(|place| at - place <= WINDOW && best.0 < LONG)
            else {
                break;
            };
            // (one that is longer has the byte after the best's end)
            if at + best.0 < end && data[place + best.0] == data[at + best.0] {
                let length = data[at..end]
                    .iter()
                    .zip(&data[place..])
                    .take_while(|(a, b)| a == b)
                    .count();
                if length >= SHORTEST && length > best.0 {
                    best = (length, (at - place) as u16);
                }
            }
            other = before[place];
        }
        found[at] = best;
    }
    found
}

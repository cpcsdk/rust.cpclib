//! LZ4 frames, as small as the format allows: the bytes are compressed once and read many times.
//!
//! `lz4_flex` reads them, but only has the fast compressor of the format; this one looks for the
//! longest match at every byte, then for the cheapest way through them.

use std::hash::Hasher;
use std::io::Read;

use twox_hash::XxHash32;

const MAGIC: [u8; 4] = [0x04, 0x22, 0x4D, 0x18];
/// The longest block of a frame, and its code.
const BLOCK: usize = 4 << 20;
const BLOCK_CODE: u8 = 7 << 4;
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

pub(crate) fn is_frame(data: &[u8]) -> bool {
    data.starts_with(&MAGIC)
}

/// The content of the frame `data`, of `longest` bytes at most.
pub(crate) fn unpacked(data: &[u8], longest: u64) -> Result<Vec<u8>, String> {
    let mut plain = Vec::new();
    lz4_flex::frame::FrameDecoder::new(data)
        .take(longest + 1)
        .read_to_end(&mut plain)
        .map_err(|e| format!("the LZ4 frame cannot be read: {e}"))?;
    if plain.len() as u64 > longest {
        return Err(format!("more than {} MB once uncompressed", longest >> 20));
    }
    Ok(plain)
}

/// `data` in a frame: independent blocks, its size and its checksum told.
pub(crate) fn packed(data: &[u8]) -> Vec<u8> {
    // version 1, independent blocks, the size of the content, its checksum
    let mut header = vec![0b0110_1100, BLOCK_CODE];
    header.extend((data.len() as u64).to_le_bytes());
    let mut out = MAGIC.to_vec();
    out.extend(&header);
    out.push((checksum(&header) >> 8) as u8);
    for plain in data.chunks(BLOCK) {
        let packed = block(plain);
        if packed.len() < plain.len() {
            out.extend((packed.len() as u32).to_le_bytes());
            out.extend(packed);
        }
        else {
            out.extend((plain.len() as u32 | 1 << 31).to_le_bytes());
            out.extend(plain);
        }
    }
    out.extend([0; 4]);
    out.extend(checksum(data).to_le_bytes());
    out
}

fn checksum(data: &[u8]) -> u32 {
    let mut hash = XxHash32::with_seed(0);
    hash.write(data);
    hash.finish() as u32
}

/// The bytes a length takes after the token.
fn extended(length: usize) -> u32 {
    if length < 15 {
        0
    }
    else {
        ((length - 15) / 255 + 1) as u32
    }
}

fn block(data: &[u8]) -> Vec<u8> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_packed_is_unpacked() {
        let mut noise = 1u32;
        let mut random = |count: usize, values: u32| -> Vec<u8> {
            (0..count)
                .map(|_| {
                    noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    ((noise >> 16) % values) as u8
                })
                .collect()
        };
        let mut far = random(0x10000, 256);
        far.extend(far.clone());
        let cases = [
            vec![],
            vec![1],
            vec![0; 12],
            vec![0; 13],
            vec![7; 300],
            vec![0; BLOCK + 1000],
            random(100_000, 2),
            random(100_000, 256),
            far,
            (0..70_000u32).flat_map(|n| (n / 7).to_le_bytes()).collect()
        ];
        for plain in cases {
            let packed = packed(&plain);
            assert!(is_frame(&packed));
            assert_eq!(
                unpacked(&packed, 1 << 30).unwrap(),
                plain,
                "{} bytes",
                plain.len()
            );
        }
    }

    #[test]
    fn it_is_smaller_than_what_the_fast_compressor_makes() {
        let text: Vec<u8> = (0..4000u32)
            .flat_map(|n| format!("line {} of {}\n", n * n % 977, n % 13).into_bytes())
            .collect();
        let fast = lz4_flex::block::compress(&text).len();
        let small = packed(&text).len();
        assert!(small < fast * 9 / 10, "{small}, {fast} the fast way");
    }

    #[test]
    fn a_frame_that_holds_too_much_is_refused() {
        assert!(unpacked(&packed(&[0; 5000]), 4999).is_err());
    }
}

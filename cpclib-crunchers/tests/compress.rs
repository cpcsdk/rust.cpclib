use cpclib_crunchers::CompressMethod;
#[cfg(feature = "lzsa")]
use cpclib_crunchers::lzsa::LzsaMinMatch;
#[cfg(feature = "shrinkler")]
use cpclib_crunchers::shrinkler::ShrinklerConfiguration;

static DATA_TO_CRUNCH: &[u8] = "AAAAAAAAAAAAAAAAABNBNBNBNBAAAAAAAAACVCBCBCA".as_bytes();

fn crunch_any(method: CompressMethod) {
    let res = method.compress(DATA_TO_CRUNCH).unwrap();
    dbg!(res.len(), DATA_TO_CRUNCH.len());
    assert!(res.len() < DATA_TO_CRUNCH.len());
}

#[test]
#[cfg(feature = "apultra")]
fn crunch_apultra() {
    crunch_any(CompressMethod::Apultra)
}

#[test]
#[cfg(feature = "exomizer")]
fn crunch_exomizer() {
    crunch_any(CompressMethod::Exomizer)
}

#[test]
#[cfg(feature = "zx0")]
fn crunch_zx0() {
    crunch_any(CompressMethod::Zx0);
    crunch_any(CompressMethod::BackwardZx0)
}

#[test]
#[cfg(feature = "zx7")]
fn crunch_zx7() {
    crunch_any(CompressMethod::Zx7);
}

#[test]
#[cfg(feature = "pucrunch")]
fn crunch_pucrunch() {
    crunch_any(CompressMethod::Pucrunch);
}

#[test]
#[cfg(feature = "shrinkler")]
fn crunch_shrinkler() {
    crunch_any(CompressMethod::Shrinkler(ShrinklerConfiguration {
        iterations: 10,
        log: false
    }))
}

#[test]
#[cfg(feature = "lz4")]
fn crunch_lz4() {
    crunch_any(CompressMethod::Lz4)
}

/// What another program decrunches is what was crunched, whatever its length.
#[test]
#[cfg(feature = "lz4")]
fn lz4_blocks_are_read_again() {
    let mut noise = 1u32;
    let mut random = |count: usize, values: u32| -> Vec<u8> {
        (0..count)
            .map(|_| {
                noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                ((noise >> 16) % values) as u8
            })
            .collect()
    };
    // (a copy as far as a match reaches, and one byte farther)
    let mut far = random(0xFFFF, 256);
    far.extend(far.clone());
    let mut too_far = random(0x10000, 256);
    too_far.extend(too_far.clone());
    let cases = [
        vec![],
        vec![1],
        vec![0; 12],
        vec![0; 13],
        vec![7; 300],
        vec![0; 1_000_000],
        random(100_000, 2),
        random(100_000, 256),
        far,
        too_far,
        (0..70_000u32).flat_map(|n| (n / 7).to_le_bytes()).collect()
    ];
    for plain in cases {
        let crunched = CompressMethod::Lz4.compress(&plain).unwrap();
        let read = lz4_flex::block::decompress(&crunched, plain.len()).unwrap();
        assert_eq!(read, plain, "{} bytes", plain.len());
    }
}

#[test]
#[cfg(feature = "lz4")]
fn lz4_is_smaller_than_the_fast_way() {
    let text: Vec<u8> = (0..4000u32)
        .flat_map(|n| format!("line {} of {}\n", n * n % 977, n % 13).into_bytes())
        .collect();
    let fast = lz4_flex::block::compress(&text).len();
    let small = CompressMethod::Lz4.compress(&text).unwrap().len();
    assert!(small < fast * 9 / 10, "{small}, {fast} the fast way");
}

#[test]
#[cfg(feature = "lz48")]
fn crunch_lz48() {
    crunch_any(CompressMethod::Lz48)
}

#[test]
#[cfg(feature = "lz49")]
fn crunch_lz49() {
    crunch_any(CompressMethod::Lz49)
}

#[test]
#[cfg(feature = "upkr")]
fn crunch_upkr() {
    crunch_any(CompressMethod::Upkr)
}

#[test]
#[cfg(feature = "lzsa")]
fn crunch_lzsa() {
    crunch_any(CompressMethod::Lzsa(
        cpclib_crunchers::lzsa::LzsaVersion::V1,
        None
    ));
    crunch_any(CompressMethod::Lzsa(
        cpclib_crunchers::lzsa::LzsaVersion::V2,
        None
    ));
    crunch_any(CompressMethod::Lzsa(
        cpclib_crunchers::lzsa::LzsaVersion::V1,
        Some(LzsaMinMatch::Val4)
    ));
    crunch_any(CompressMethod::Lzsa(
        cpclib_crunchers::lzsa::LzsaVersion::V2,
        Some(LzsaMinMatch::Val4)
    ));
}

#[test]
#[cfg(feature = "bzpack")]
fn crunch_bzpack() {
    crunch_any(CompressMethod::Lzm);
    crunch_any(CompressMethod::BackwardLzm);
    crunch_any(CompressMethod::Ef8);
    crunch_any(CompressMethod::BackwardEf8);
    crunch_any(CompressMethod::Bx0);
    crunch_any(CompressMethod::BackwardBx0);
    crunch_any(CompressMethod::Bx2);
    crunch_any(CompressMethod::BackwardBx2);
}

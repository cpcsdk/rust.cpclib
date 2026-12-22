//! Malformed or unusual cartridge images: an error, never a panic (a truncated download must not
//! bring down the program reading it), and RIFF's padding of odd chunks.
use cpclib_cpr::Cpr;

fn riff(body: &[u8]) -> Vec<u8> {
    let mut v = b"RIFF".to_vec();
    v.extend_from_slice(&(body.len() as u32).to_le_bytes());
    v.extend_from_slice(body);
    v
}

fn chunk(code: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = code.to_vec();
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(data);
    v
}

#[test]
fn malformed_images_are_errors() {
    assert!(Cpr::from_buffer(vec![1, 2, 3]).is_err(), "3 bytes");
    assert!(Cpr::from_buffer(riff(b"")).is_err(), "RIFF without AMS!");
    let mut cut = b"AMS!".to_vec();
    cut.extend(chunk(b"cb00", &[0; 16384]));
    cut.truncate(4 + 8 + 100);
    assert!(Cpr::from_buffer(riff(&cut)).is_err(), "a bank cut short");
    let mut header = b"AMS!cb0".to_vec();
    header.push(0);
    assert!(Cpr::from_buffer(riff(&header)).is_err(), "a chunk header cut short");
}

#[test]
fn a_fmt_chunk_and_a_padded_odd_chunk_are_read() {
    let mut body = b"AMS!".to_vec();
    body.extend(chunk(b"fmt ", &[]));
    body.extend(chunk(b"cb00", &[0x55; 16384]));
    body.extend(chunk(b"REMU", &[1, 2, 3]));
    body.push(0); // the pad byte
    body.extend(chunk(b"cb01", &[0xaa; 16384]));
    let cpr = Cpr::from_buffer(riff(&body)).expect("a valid image");
    assert_eq!(cpr.banks().len(), 2);
    assert_eq!(cpr.extra().len(), 1);
    assert_eq!(cpr.extra()[0].data(), &[1, 2, 3]);
    // the same without the pad byte (as some tools write it)
    let mut unpadded = b"AMS!".to_vec();
    unpadded.extend(chunk(b"cb00", &[0x55; 16384]));
    unpadded.extend(chunk(b"REMU", &[1, 2, 3]));
    unpadded.extend(chunk(b"cb01", &[0xaa; 16384]));
    let cpr = Cpr::from_buffer(riff(&unpadded)).expect("a valid image");
    assert_eq!(cpr.banks().len(), 2);
}

//! The open link's frames and bursts: header and payload formats, the preamble detector, and
//! bursts found in a stream of noise.

use std::f64::consts::PI;
use vara_native::airframe::*;
use vara_native::burst::{BurstRx, BurstTx, Frames};
use vara_native::dat::Bandwidth;
use vara_native::modes::control_level;
use vara_native::sync::{preamble, Detector, PREAMBLE_LEN};
use vara_native::tables::Rng;

fn gauss(rng: &mut Rng) -> f64 {
    let u1 = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64 + 1e-300;
    let u2 = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
    (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
}

fn header() -> Header {
    Header { kind: Kind::Data, from: "N0CALL".into(), to: "N1CALL-7".into(), seq: 3, ack: 9, flags: FLAG_MORE, level: 11, bw_tenths: 230 }
}

#[test]
fn crc32_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[test]
fn header_round_trips_and_rejects_damage() {
    let h = header();
    let b = h.to_bytes();
    assert_eq!(b.len(), HEADER_BYTES);
    assert_eq!(control_level(Bandwidth::Hz2300).info_bits as usize, HEADER_BYTES * 8);
    assert_eq!(Header::from_bytes(&b).unwrap(), h);
    for i in [0, 5, 20, 31] {
        let mut bad = b;
        bad[i] ^= 0x10;
        assert!(Header::from_bytes(&bad).is_err(), "byte {i}");
    }
}

#[test]
fn payload_round_trips() {
    let data = b"FC EM TJKYEIMMHSRB 527 123 0\r";
    let f = pack_payload(data, 7197).unwrap();
    assert_eq!(f.len(), 7197 / 8);
    assert_eq!(unpack_payload(&f).unwrap(), data);
    assert_eq!(payload_capacity(7197), 893);
    assert!(pack_payload(&[0; 894], 7197).is_none());
    let mut bad = f.clone();
    bad[4] ^= 1;
    assert_eq!(unpack_payload(&bad), Err(FrameDataError::Crc));
}

#[test]
fn bits_and_bytes() {
    assert_eq!(bytes_to_bits(&[0b1010_0001], 8), [1, 0, 1, 0, 0, 0, 0, 1]);
    assert_eq!(bits_to_bytes(&[1, 0, 1, 0, 0, 0, 0, 1, 1]), [0b1010_0001]);
}

#[test]
fn control_frames_are_short() {
    for (bw, symbols) in [(Bandwidth::Hz500, 26), (Bandwidth::Hz2300, 8), (Bandwidth::Hz2750, 7)] {
        assert_eq!(control_level(bw).frame_symbols, Some(symbols), "{bw:?}");
    }
}

#[test]
fn detector_finds_a_clean_preamble_exactly() {
    let p = preamble(Bandwidth::Hz2300);
    assert_eq!(p.len(), PREAMBLE_LEN);
    let mut buf = vec![0.0; 3000];
    buf.extend(&p);
    buf.extend(vec![0.0; 8000]);
    let d = Detector::new(Bandwidth::Hz2300);
    let f = d.search(&buf, 1000, 1000).unwrap();
    assert_eq!(f.symbol_start, 1000 + 3000 + 128);
    assert!(f.strength > 0.99);
}

#[test]
fn detector_ignores_noise() {
    let mut rng = Rng::new(9);
    let buf: Vec<f64> = (0..48_000 * 10).map(|_| 0.1 * gauss(&mut rng)).collect();
    let d = Detector::new(Bandwidth::Hz2300);
    assert!(d.search(&buf, 0, 0).is_err());
}

/// Bursts at random places in a long stream of noise, pushed in odd block sizes.
fn stream_test(bw: Bandwidth, noise_rms: f64, payload: Option<&[u8]>, seed: u64) -> Vec<vara_native::burst::Received> {
    let frames = Frames::new(bw).unwrap();
    let mut tx = BurstTx::new(frames.clone(), seed);
    let mut rx = BurstRx::new(frames);
    let mut rng = Rng::new(seed);
    let mut stream: Vec<f64> = Vec::new();
    let level = 10.min(*tx.frames().levels().last().unwrap()).max(tx.frames().levels()[0]);
    for i in 0..3 {
        stream.extend((0..5000 + rng.below(20_000)).map(|_| 0.0));
        let mut h = header();
        h.seq = i;
        h.level = level;
        stream.extend(tx.burst(&h, payload).unwrap());
    }
    stream.extend(vec![0.0; 10_000]);
    stream.iter_mut().for_each(|v| *v += noise_rms * gauss(&mut rng));
    let mut got = Vec::new();
    let mut i = 0;
    while i < stream.len() {
        let n = (1 + rng.below(9000) as usize).min(stream.len() - i);
        got.extend(rx.push(&stream[i..i + n]));
        i += n;
    }
    got
}

#[test]
fn finds_header_only_bursts_in_noise() {
    // Burst RMS 0.125; noise 0.1 over 24 kHz is about 9 dB below the signal in 3 kHz.
    let got = stream_test(Bandwidth::Hz2300, 0.1, None, 1);
    assert_eq!(got.iter().map(|r| r.header.seq).collect::<Vec<_>>(), [0, 1, 2]);
    assert!(got.iter().all(|r| r.payload.is_none()));
}

#[test]
fn finds_bursts_with_payloads() {
    let data = b"The quick brown fox jumps over the lazy dog".repeat(10);
    let got = stream_test(Bandwidth::Hz2300, 0.05, Some(&data), 2);
    assert_eq!(got.len(), 3);
    for r in &got {
        assert_eq!(r.payload.as_ref().unwrap().as_ref().unwrap(), &data);
        assert!(r.header.has(FLAG_PAYLOAD));
    }
}

#[test]
fn works_in_every_bandwidth() {
    for bw in [Bandwidth::Hz500, Bandwidth::Hz2750] {
        let got = stream_test(bw, 0.03, Some(b"hello"), 3);
        assert_eq!(got.len(), 3, "{bw:?}");
        assert!(got.iter().all(|r| r.payload.as_ref().unwrap().as_ref().unwrap() == b"hello"));
    }
}

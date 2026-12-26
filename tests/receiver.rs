//! Receive side against the transmitter: turbo decoder, differential demodulator and whole
//! frames over simulated channels. Every test runs on the open tables, so none needs VARA_DIR.

use std::f64::consts::PI;
use vara_native::dat::Bandwidth;
use vara_native::demod::channel_deinterleave;
use vara_native::fft::{fft, ifft, Complex};
use vara_native::frame::channel_interleave;
use vara_native::modes::levels;
use vara_native::phy::PskFrame;
use vara_native::tables::{open_tables, permutation, pilot_grid, Rng};
use vara_native::turbo::{coded_len, decode, encode};

fn random_bits(n: usize, rng: &mut Rng) -> Vec<u8> {
    (0..n).map(|_| (rng.next_u64() >> 63) as u8).collect()
}

/// Standard normal by Box–Muller.
fn gauss(rng: &mut Rng) -> f64 {
    let u1 = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64 + 1e-300;
    let u2 = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
    (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
}

fn errors(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

const RATES: [(u8, u8); 6] = [(1, 3), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6)];

// ---------------------------------------------------------------------------------------------
// Turbo decoder alone, on BPSK symbols
// ---------------------------------------------------------------------------------------------

/// Channel LLRs of coded bits sent as BPSK (0 -> +1) through AWGN at `ebn0_db`.
fn bpsk_awgn(coded: &[u8], rate: (u8, u8), ebn0_db: f64, rng: &mut Rng) -> Vec<f64> {
    let r = rate.0 as f64 / rate.1 as f64;
    let sigma2 = 1.0 / (2.0 * r * 10f64.powf(ebn0_db / 10.0));
    coded
        .iter()
        .map(|&b| {
            let y = (1.0 - 2.0 * b as f64) + sigma2.sqrt() * gauss(rng);
            2.0 * y / sigma2
        })
        .collect()
}

#[test]
fn turbo_decodes_noiseless_frames_at_every_rate() {
    let mut rng = Rng::new(1);
    for rate in RATES {
        for k in [40, 333, 1000] {
            let pi = permutation(k, 7 + k as u64);
            let info = random_bits(k, &mut rng);
            let coded = encode(&info, &pi, rate).unwrap();
            assert_eq!(coded.len(), coded_len(k, rate).unwrap());
            let llrs: Vec<f64> = coded.iter().map(|&b| if b == 0 { 4.0 } else { -4.0 }).collect();
            let d = decode(&llrs, &pi, rate, 8).unwrap();
            assert_eq!(d.bits, info, "rate {rate:?} k {k}");
            assert!(d.iterations <= 3, "noiseless frame took {} iterations", d.iterations);
        }
    }
}

// A turbo code must beat the uncoded channel by far: at Eb/N0 = 2 dB uncoded BPSK has a BER of
// 3.8e-2, a rate-1/2 turbo code with a 1000-bit frame well under 1e-3.
#[test]
fn turbo_corrects_noise_at_rate_one_half() {
    let mut rng = Rng::new(2);
    let k = 1000;
    let pi = permutation(k, 99);
    let (mut errs, mut bits) = (0, 0);
    for _ in 0..20 {
        let info = random_bits(k, &mut rng);
        let coded = encode(&info, &pi, (1, 2)).unwrap();
        let llrs = bpsk_awgn(&coded, (1, 2), 2.0, &mut rng);
        let d = decode(&llrs, &pi, (1, 2), 10).unwrap();
        errs += errors(&d.bits, &info);
        bits += k;
    }
    let ber = errs as f64 / bits as f64;
    assert!(ber < 1e-3, "BER {ber:.2e} at Eb/N0 2 dB");
}

// More iterations should never make the average worse; the first iteration alone is clearly
// weaker than ten at a noise level near the waterfall.
#[test]
fn turbo_iterations_help() {
    let mut rng = Rng::new(3);
    let k = 1000;
    let pi = permutation(k, 5);
    let (mut e1, mut e10) = (0, 0);
    for _ in 0..15 {
        let info = random_bits(k, &mut rng);
        let coded = encode(&info, &pi, (1, 3)).unwrap();
        let llrs = bpsk_awgn(&coded, (1, 3), 0.6, &mut rng);
        e1 += errors(&decode(&llrs, &pi, (1, 3), 1).unwrap().bits, &info);
        e10 += errors(&decode(&llrs, &pi, (1, 3), 10).unwrap().bits, &info);
    }
    assert!(e10 * 3 < e1.max(1), "1 iteration: {e1} errors, 10: {e10}");
}

#[test]
fn decoder_rejects_bad_inputs() {
    assert!(decode(&[0.0; 30], &[0, 0], (1, 2), 4).is_err());
    assert!(decode(&[0.0; 30], &[0, 1], (7, 8), 4).is_err());
}

// ---------------------------------------------------------------------------------------------
// Open tables
// ---------------------------------------------------------------------------------------------

#[test]
fn open_tables_fit_every_dpsk_ofdm_level() {
    for bw in [Bandwidth::Hz500, Bandwidth::Hz2300, Bandwidth::Hz2750] {
        for n in PskFrame::ofdm_dpsk_levels(bw) {
            let lv = levels(bw).iter().find(|l| l.level == n).unwrap();
            let t = open_tables(bw, lv).unwrap();
            let bits = lv.modulation.bits_per_symbol().unwrap() as usize;
            assert_eq!(t.map.data_cells() * bits, lv.coded_bits as usize, "{bw:?} level {n}");
            assert_eq!(t.map.pilot_count(), lv.pilots().unwrap(), "{bw:?} level {n}");
            assert_eq!(t.info_interleaver.len(), lv.info_bits as usize);
            assert!(coded_len(lv.info_bits as usize, lv.code_rate).unwrap() <= lv.coded_bits as usize);
        }
    }
}

#[test]
fn open_tables_are_reproducible_and_distinct() {
    let lv = levels(Bandwidth::Hz2300).iter().find(|l| l.level == 10).unwrap();
    let a = open_tables(Bandwidth::Hz2300, lv).unwrap();
    let b = open_tables(Bandwidth::Hz2300, lv).unwrap();
    assert_eq!(a.info_interleaver, b.info_interleaver);
    assert_eq!(a.channel_interleaver, b.channel_interleaver);
    assert_ne!(a.info_interleaver[..20], (0..20).collect::<Vec<u16>>()[..], "not shuffled");
    // Pinned, so a change to the generator cannot pass unnoticed: it would break the air link
    // between stations running different versions.
    assert_eq!(a.info_interleaver[..6], [6693, 5011, 975, 3547, 5098, 1432]);
}

#[test]
fn pilots_never_sit_on_the_reference_symbol() {
    let g = pilot_grid(149, 49, 1);
    assert!(g[0].iter().all(|p| !p) && g[1].iter().all(|p| !p));
    // Staggered: the 49 pilots are spread over many symbol times.
    let times = g.iter().filter(|s| s.iter().any(|&p| p)).count();
    assert!(times > 30, "pilots on {times} symbol times only");
}

#[test]
fn channel_deinterleave_inverts_interleave() {
    let mut rng = Rng::new(4);
    let a = permutation(500, 11);
    let coded = random_bits(480, &mut rng);
    let x = channel_interleave(&coded, &a).unwrap();
    let llr_x: Vec<f64> = x.iter().map(|&b| 1.0 - 2.0 * b as f64).collect();
    let back = channel_deinterleave(&llr_x, &a, coded.len()).unwrap();
    let hard: Vec<u8> = back.iter().map(|&l| (l < 0.0) as u8).collect();
    assert_eq!(hard, coded);
}

// ---------------------------------------------------------------------------------------------
// Whole frames over simulated channels
// ---------------------------------------------------------------------------------------------

/// Signal power over noise power in a 3 kHz band, as SSB modem figures are quoted. The noise is
/// white over the whole 0..24 kHz of the 48 kHz audio.
fn add_noise(audio: &mut [f64], snr_3k_db: f64, rng: &mut Rng) {
    let p = audio.iter().map(|v| v * v).sum::<f64>() / audio.len() as f64;
    let noise_in_3k = p / 10f64.powf(snr_3k_db / 10.0);
    let sigma = (noise_in_3k * 24_000.0 / 3_000.0).sqrt();
    audio.iter_mut().for_each(|v| *v += sigma * gauss(rng));
}

/// Analytic signal by FFT: negative frequencies removed, positive doubled.
fn analytic(x: &[f64]) -> Vec<Complex> {
    let n = x.len().next_power_of_two();
    let mut s: Vec<Complex> = x.iter().map(|&v| Complex::new(v, 0.0)).chain(std::iter::repeat(Complex::new(0.0, 0.0))).take(n).collect();
    fft(&mut s);
    for (k, v) in s.iter_mut().enumerate() {
        *v = match k {
            0 => *v,
            k if k < n / 2 => v.scale(2.0),
            k if k == n / 2 => *v,
            _ => Complex::new(0.0, 0.0),
        };
    }
    ifft(&mut s);
    s.truncate(x.len());
    s
}

/// A slowly fading tap: a sum of sinusoids with Doppler frequencies up to `spread_hz`
/// (Jakes-style), unit mean power.
struct Fading {
    tones: Vec<(f64, f64, f64)>,
}

impl Fading {
    fn new(spread_hz: f64, rng: &mut Rng) -> Fading {
        let n = 8;
        let u = |rng: &mut Rng| (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
        let tones = (0..n).map(|_| ((2.0 * PI * u(rng)).cos() * spread_hz, 2.0 * PI * u(rng), 2.0 * PI * u(rng))).collect();
        Fading { tones }
    }
    fn gain(&self, t: f64) -> Complex {
        let n = self.tones.len() as f64;
        self.tones.iter().fold(Complex::new(0.0, 0.0), |acc, &(f, a, b)| {
            acc + Complex::new((2.0 * PI * f * t + a).cos(), (2.0 * PI * f * t + b).sin()).scale((1.0 / n).sqrt())
        })
    }
}

/// HF channel in the style of Watterson's model: two independently fading paths, the second
/// delayed, plus a frequency offset.
fn hf_channel(audio: &[f64], delay_ms: f64, spread_hz: f64, offset_hz: f64, rng: &mut Rng) -> Vec<f64> {
    let fs = 48_000.0;
    let a = analytic(audio);
    let (f1, f2) = (Fading::new(spread_hz, rng), Fading::new(spread_hz, rng));
    let lag = (delay_ms * fs / 1000.0).round() as usize;
    (0..audio.len())
        .map(|n| {
            let t = n as f64 / fs;
            let mut y = a[n] * f1.gain(t);
            if n >= lag {
                y = y + a[n - lag] * f2.gain(t);
            }
            (y * Complex::from_angle(2.0 * PI * offset_hz * t)).re * std::f64::consts::FRAC_1_SQRT_2
        })
        .collect()
}

fn frame_errors(frame: &PskFrame, channel: impl Fn(&[f64], &mut Rng) -> Vec<f64>, trials: usize, seed: u64) -> (usize, usize, usize) {
    let mut rng = Rng::new(seed);
    let (mut bit_errs, mut bad_frames) = (0, 0);
    for _ in 0..trials {
        let info = random_bits(frame.info_bits(), &mut rng);
        let audio = frame.modulate(&info, &mut rng).unwrap();
        let rx = channel(&audio, &mut rng);
        let got = frame.demodulate(&rx).unwrap();
        let e = errors(&got.bits, &info);
        bit_errs += e;
        bad_frames += (e > 0) as usize;
    }
    (bit_errs, bad_frames, trials * frame.info_bits())
}

#[test]
fn frames_round_trip_without_noise_on_every_level() {
    let mut rng = Rng::new(5);
    for bw in [Bandwidth::Hz500, Bandwidth::Hz2300, Bandwidth::Hz2750] {
        for n in PskFrame::ofdm_dpsk_levels(bw) {
            let f = PskFrame::open(bw, n).unwrap();
            let info = random_bits(f.info_bits(), &mut rng);
            let audio = f.modulate(&info, &mut rng).unwrap();
            assert_eq!(audio.len(), f.samples());
            assert_eq!(f.demodulate(&audio).unwrap().bits, info, "{bw:?} level {n}");
        }
    }
}

// The most robust OFDM level of 2300 Hz (QPSK, rate 1/2, 2011 bit/s) over white noise.
// Clean frames well above the threshold, mostly broken frames far below it.
#[test]
fn level_10_over_awgn() {
    let f = PskFrame::open(Bandwidth::Hz2300, 10).unwrap();
    let (e, bad, _) = frame_errors(&f, |a, r| { let mut v = a.to_vec(); add_noise(&mut v, 6.0, r); v }, 3, 10);
    assert_eq!((e, bad), (0, 0), "SNR 6 dB");
    let (_, bad, _) = frame_errors(&f, |a, r| { let mut v = a.to_vec(); add_noise(&mut v, -6.0, r); v }, 3, 11);
    assert_eq!(bad, 3, "SNR -6 dB should not decode");
}

// Two fading paths 1 ms apart (inside the 2.67 ms cyclic prefix), 0.5 Hz Doppler spread and a
// 1 Hz frequency offset: a moderate HF path. Differential detection copes without equalising.
#[test]
fn level_10_over_a_fading_two_path_channel() {
    let f = PskFrame::open(Bandwidth::Hz2300, 10).unwrap();
    let ch = |a: &[f64], r: &mut Rng| {
        let mut v = hf_channel(a, 1.0, 0.5, 1.0, r);
        add_noise(&mut v, 12.0, r);
        v
    };
    let (e, bad, n) = frame_errors(&f, ch, 4, 12);
    assert!(bad <= 1 && (e as f64 / n as f64) < 1e-3, "{bad} of 4 frames bad, {e} bit errors");
}

/// Bit error rate against SNR for one level, printed for the documentation
/// (`cargo test --release --test receiver ber_table -- --ignored --nocapture`).
#[test]
#[ignore = "slow: prints a BER table for doc/receiver.md"]
fn ber_table() {
    for (bw, level) in [(Bandwidth::Hz2300, 10), (Bandwidth::Hz2300, 11), (Bandwidth::Hz2300, 12), (Bandwidth::Hz2300, 13), (Bandwidth::Hz2300, 14), (Bandwidth::Hz500, 7)] {
        let f = PskFrame::open(bw, level).unwrap();
        print!("{bw:?} L{level:>2} {:>5} bit/s |", f.level.net_bps);
        for snr in [-4.0, -2.0, 0.0, 2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0] {
            let (e, bad, n) = frame_errors(&f, |a, r| { let mut v = a.to_vec(); add_noise(&mut v, snr, r); v }, 6, 1000 + snr as u64);
            print!(" {snr:>4}dB {:.0e}/{bad}", e as f64 / n as f64);
        }
        println!();
    }
}

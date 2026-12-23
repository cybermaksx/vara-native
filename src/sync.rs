//! Finding bursts in a stream of audio: a known preamble and a detector for it.
//!
//! The preamble is one OFDM symbol of known QPSK cells on the bandwidth's carriers, sent twice
//! after a cyclic prefix: 128 + 2 x 1024 samples (45 ms). The detector correlates the incoming
//! audio with the analytic (complex) form of that symbol, so the carriers' unknown phases after
//! the radio path do not matter, and normalises by the audio energy in the window. A burst is
//! declared where the normalised correlation is above a threshold both at a lag and one symbol
//! later. This is vara-native's own preamble, not the original's.

use crate::dat::Bandwidth;
use crate::fft::{fft, ifft, Complex};
use crate::modes::control_level;
use crate::ofdm::{CP_LEN, FFT_LEN};
use crate::tables::Rng;

pub const PREAMBLE_LEN: usize = CP_LEN + 2 * FFT_LEN;

/// FFT size of the overlap-save correlator.
const BLOCK: usize = 4 * FFT_LEN;
/// Correlation lags produced per block.
const STEP: usize = BLOCK - FFT_LEN + 1;
/// Normalised correlation needed to declare a preamble. Noise alone gives about
/// 1/sqrt(1024) = 0.03 per lag; a clean preamble 1, and about 0.5 at an in-band SNR of 0 dB with
/// white noise over the whole audio band.
pub const THRESHOLD: f64 = 0.22;
/// After a first crossing, the best lag is looked for this far on. A window that holds only the
/// cyclic prefix, or the start of the symbol after silence, can cross the threshold up to a
/// symbol early, so the search covers a whole symbol plus room for multipath.
const PEAK_SEARCH: usize = FFT_LEN + 320;

/// The known symbol body (1024 samples) for a bandwidth.
pub fn preamble_symbol(bw: Bandwidth) -> Vec<f64> {
    let level = control_level(bw);
    let bins = level.ofdm_bins().expect("control level is OFDM");
    let mut rng = Rng::new(0x5052_4541_4D42_4C45 ^ bins.start().to_owned() as u64);
    let mut spec = vec![Complex::new(0.0, 0.0); FFT_LEN];
    let half = FFT_LEN as f64 / 2.0;
    for k in bins {
        let c = Complex::from_angle(std::f64::consts::FRAC_PI_2 * rng.below(4) as f64 + std::f64::consts::FRAC_PI_4);
        spec[k as usize] = c.scale(half);
        spec[FFT_LEN - k as usize] = c.conj().scale(half);
    }
    ifft(&mut spec);
    spec.iter().map(|v| v.re).collect()
}

/// Cyclic prefix, then the symbol twice.
pub fn preamble(bw: Bandwidth) -> Vec<f64> {
    let s = preamble_symbol(bw);
    let mut out = s[FFT_LEN - CP_LEN..].to_vec();
    out.extend_from_slice(&s);
    out.extend_from_slice(&s);
    out
}

/// Analytic form of a real block: negative frequencies removed, positive doubled.
fn analytic(x: &[f64]) -> Vec<Complex> {
    let n = x.len();
    let mut s: Vec<Complex> = x.iter().map(|&v| Complex::new(v, 0.0)).collect();
    fft(&mut s);
    for (k, v) in s.iter_mut().enumerate() {
        if k > 0 && k < n / 2 {
            *v = v.scale(2.0);
        } else if k > n / 2 {
            *v = Complex::new(0.0, 0.0);
        }
    }
    ifft(&mut s);
    s
}

/// A detected preamble.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    /// Absolute sample index where the first symbol body starts (after the cyclic prefix).
    pub symbol_start: u64,
    /// Normalised correlation at that lag, 0..1.
    pub strength: f64,
}

impl Found {
    /// First sample after the preamble, where the burst's first frame begins.
    pub fn frame_start(&self) -> u64 {
        self.symbol_start + 2 * FFT_LEN as u64
    }
}

/// Correlator over a sample buffer owned by the caller.
#[derive(Debug, Clone)]
pub struct Detector {
    /// Spectrum of the analytic template, conjugated, zero-padded to `BLOCK`.
    template_conj: Vec<Complex>,
    template_energy: f64,
    template: Vec<Complex>,
}

impl Detector {
    pub fn new(bw: Bandwidth) -> Detector {
        let sym = preamble_symbol(bw);
        let template = analytic(&sym);
        let template_energy = template.iter().map(|c| c.re * c.re + c.im * c.im).sum::<f64>();
        let mut padded = template.clone();
        padded.resize(BLOCK, Complex::new(0.0, 0.0));
        fft(&mut padded);
        Detector { template_conj: padded.iter().map(|c| c.conj()).collect(), template_energy, template }
    }

    /// Normalised correlation at one lag: |sum x[n] t*[n]| / sqrt(E_t * E_x) scaled so that a
    /// clean copy gives 1 (the analytic template carries twice the energy of the real signal).
    fn direct(&self, x: &[f64]) -> f64 {
        let ex: f64 = x.iter().map(|v| v * v).sum();
        if ex <= 0.0 {
            return 0.0;
        }
        let acc = x.iter().zip(&self.template).fold(Complex::new(0.0, 0.0), |a, (&v, t)| a + t.conj().scale(v));
        acc.norm() / (self.template_energy * ex / 2.0).sqrt()
    }

    /// Looks for a preamble in `buf`, whose first sample has absolute index `base`, at lags from
    /// `from` on. Returns the preamble, or the first lag still to be searched once more audio
    /// has arrived. Only lags whose whole preamble lies in the buffer are tried.
    pub fn search(&self, buf: &[f64], base: u64, from: u64) -> Result<Found, u64> {
        let mut lag = from.max(base);
        // Room needed past a lag: both symbols, plus the peak search.
        let need = 2 * FFT_LEN + PEAK_SEARCH;
        while (lag - base) as usize + BLOCK <= buf.len() {
            let start = (lag - base) as usize;
            let block = &buf[start..start + BLOCK];
            let mut spec: Vec<Complex> = block.iter().map(|&v| Complex::new(v, 0.0)).collect();
            fft(&mut spec);
            for (s, t) in spec.iter_mut().zip(&self.template_conj) {
                *s = *s * *t;
            }
            ifft(&mut spec);
            // Running window energy for the normalisation.
            let mut energy: f64 = block[..FFT_LEN].iter().map(|v| v * v).sum();
            for k in 0..STEP {
                if k > 0 {
                    let (old, new) = (block[k - 1], block[k + FFT_LEN - 1]);
                    energy += new * new - old * old;
                }
                if energy <= 1e-12 {
                    continue;
                }
                let c = spec[k].norm() / (self.template_energy * energy.max(0.0) / 2.0).sqrt();
                if c < THRESHOLD {
                    continue;
                }
                let first = lag + k as u64;
                if start + k + need > buf.len() {
                    // Not enough audio yet to confirm; come back here.
                    return Err(first);
                }
                return self.confirm(buf, base, first).ok_or(first + 1).or_else(|next| {
                    // A lone spike: keep searching after it.
                    self.search(buf, base, next)
                });
            }
            lag += STEP as u64;
        }
        Err(lag)
    }

    /// Best lag near a first crossing. A lag scores the weaker of its own correlation and the
    /// one a symbol later, so only the first copy of the preamble scores high: the second copy is
    /// followed by the header frame, and partial overlaps fail one of the two.
    fn confirm(&self, buf: &[f64], base: u64, first: u64) -> Option<Found> {
        let at = |lag: u64| {
            let i = (lag - base) as usize;
            self.direct(&buf[i..i + FFT_LEN])
        };
        let (best, strength) = (first..first + PEAK_SEARCH as u64)
            .map(|l| (l, at(l)))
            .filter(|&(_, c)| c >= THRESHOLD)
            .map(|(l, c)| (l, c.min(at(l + FFT_LEN as u64))))
            .fold((first, 0.0), |b, x| if x.1 > b.1 { x } else { b });
        (strength >= THRESHOLD).then_some(Found { symbol_start: best, strength })
    }
}

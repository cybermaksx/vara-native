//! Receive side of a differential PSK frame: soft bits from the cells, then the channel
//! interleaver undone. The inverse of `frame::assemble` and `frame::channel_interleave`.

use crate::fft::Complex;
use crate::frame::FrameError;
use crate::mapping::constellation;
use crate::modes::{Modulation, SpeedLevel};
use crate::ofdm::FrameMap;
use crate::turbo::Llr;

/// LLRs of the interleaved coded bits of a frame, in the order `assemble` consumed them.
///
/// Each data cell is compared with the cell before it on the same carrier:
/// d = r[s] conj(r[s-1]). For a point p, Re(p conj(d)) is, up to terms common to all points, the
/// log-likelihood of p having been sent; a bit's LLR is the best point with that bit 0 minus the
/// best with it 1 (max-log). The scale of d carries the carrier's own strength, so faded
/// carriers weigh less, which is what the turbo decoder wants. Max-log decoding needs no noise
/// estimate: scaling every LLR by the same factor does not change its decisions.
pub fn differential_llrs(level: &SpeedLevel, map: &FrameMap, grid: &[Vec<Complex>]) -> Result<Vec<Llr>, FrameError> {
    let per_cell = match level.modulation {
        Modulation::Fsk => return Err(FrameError::NotPsk { level: level.level }),
        Modulation::Qam16 | Modulation::Qam32 => return Err(FrameError::CoherentQam { level: level.level }),
        m => m.bits_per_symbol().unwrap_or(0) as usize,
    };
    let points = constellation(per_cell as u8).map_err(|_| FrameError::NotPsk { level: level.level })?;
    let carriers = level.carriers as usize;
    let expected = map.data_cells() * per_cell;
    if grid.len() != map.symbols() || grid.iter().any(|s| s.len() != carriers) {
        return Err(FrameError::BitCount { expected, got: grid.len() * carriers * per_cell });
    }

    let mut out = Vec::with_capacity(expected);
    let mut metrics = vec![0.0; points.len()];
    for c in 0..carriers {
        for s in 1..map.symbols() {
            if map.is_pilot(s, c) {
                continue;
            }
            let d = grid[s][c] * grid[s - 1][c].conj();
            for (m, p) in metrics.iter_mut().zip(&points) {
                *m = (*p * d.conj()).re;
            }
            for bit in 0..per_cell {
                let shift = per_cell - 1 - bit; // first bit is the most significant
                let (mut best0, mut best1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
                for (i, &m) in metrics.iter().enumerate() {
                    if (i >> shift) & 1 == 0 {
                        best0 = best0.max(m);
                    } else {
                        best1 = best1.max(m);
                    }
                }
                out.push(best0 - best1);
            }
        }
    }
    Ok(out)
}

/// Undoes `channel_interleave`: x[i] = coded[A[i]], so coded[A[i]] = x[i]. Positions at or past
/// `coded_len` held padding and are dropped.
pub fn channel_deinterleave(x: &[Llr], interleaver: &[u16], coded_len: usize) -> Result<Vec<Llr>, FrameError> {
    if x.len() != interleaver.len() || coded_len > interleaver.len() {
        return Err(FrameError::TooManyCodedBits { coded: coded_len.max(x.len()), interleaver: interleaver.len() });
    }
    let mut coded = vec![0.0; coded_len];
    for (&v, &a) in x.iter().zip(interleaver) {
        if let Some(slot) = coded.get_mut(a as usize) {
            *slot = v;
        }
    }
    Ok(coded)
}

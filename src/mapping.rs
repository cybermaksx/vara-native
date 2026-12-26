//! Constellations, built from their geometry.
//!
//! BPSK on the real axis, QPSK on the axes (not the diagonals), Gray-labelled 8PSK, a Gray square
//! 16QAM and a cross 32QAM. The first bit of a group is the most significant bit of the index.

use crate::fft::Complex;

#[derive(Debug, PartialEq, Eq)]
pub enum MappingError {
    UnsupportedBits(u8),
    NotABit,
}

pub fn constellation(bits: u8) -> Result<Vec<Complex>, MappingError> {
    Ok(match bits {
        1 => psk(&BPSK_DEG),
        2 => psk(&QPSK_DEG),
        3 => psk(&PSK8_DEG),
        4 => square(&QAM16, 1.1 / 18f64.sqrt()),
        5 => square(&QAM32, 0.3 / 2f64.sqrt()),
        b => return Err(MappingError::UnsupportedBits(b)),
    })
}

/// Unit-circle points at the given angles; values within 1e-12 of 0 are set to exactly 0.
fn psk(degrees: &[u16]) -> Vec<Complex> {
    let snap = |v: f64| if v.abs() < 1e-12 { 0.0 } else { v };
    degrees
        .iter()
        .map(|&d| {
            let a = (d as f64).to_radians();
            Complex::new(snap(a.cos()), snap(a.sin()))
        })
        .collect()
}

/// Points on an odd-integer grid, scaled by `step`.
fn square(grid: &[(i8, i8)], step: f64) -> Vec<Complex> {
    grid.iter().map(|&(i, q)| Complex::new(i as f64 * step, q as f64 * step)).collect()
}

/// Point index from bits, the first bit being the most significant.
pub fn index_msb_first(bits: &[u8]) -> Result<usize, MappingError> {
    bits.iter().try_fold(0usize, |acc, &b| match b {
        0 | 1 => Ok(acc << 1 | b as usize),
        _ => Err(MappingError::NotABit),
    })
}

// Labelling of each constellation: the angle (PSK) or grid position (QAM) of point index i.
// Gray-labelled throughout; QPSK sits on the axes rather than the diagonals.
const BPSK_DEG: [u16; 2] = [0, 180];
const QPSK_DEG: [u16; 4] = [0, 90, 270, 180];
const PSK8_DEG: [u16; 8] = [0, 45, 135, 90, 315, 270, 180, 225];

/// Gray square: two bits per axis, 00 -> -3, 01 -> -1, 11 -> +1, 10 -> +3; step 1.1 / sqrt(18).
const QAM16: [(i8, i8); 16] = [
    (-3, -3), (-3, -1), (-3, 3), (-3, 1),
    (-1, -3), (-1, -1), (-1, 3), (-1, 1),
    (3, -3), (3, -1), (3, 3), (3, 1),
    (1, -3), (1, -1), (1, 3), (1, 1),
];

/// Cross: the 6 x 6 odd grid without its corners; step 0.3 / sqrt(2).
const QAM32: [(i8, i8); 32] = [
    (1, 1), (3, 1), (3, 5), (5, 1), (1, 3), (3, 3), (1, 5), (5, 3),
    (1, -1), (3, -1), (3, -5), (5, -1), (1, -3), (3, -3), (1, -5), (5, -3),
    (-1, 1), (-3, 1), (-3, 5), (-5, 1), (-1, 3), (-3, 3), (-1, 5), (-5, 3),
    (-1, -1), (-3, -1), (-3, -5), (-5, -1), (-1, -3), (-3, -3), (-1, -5), (-5, -3),
];

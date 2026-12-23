//! Open tables: interleavers and pilot maps generated here, for running the modem without the
//! original's table files.
//!
//! The original's own tables (`src/dat.rs`) are needed to interoperate with it on the air. Two
//! vara-native stations can instead agree on these, which anyone can rebuild from this file: a
//! fixed pseudo-random generator, seeded per bandwidth, level and table, drives a Fisher–Yates
//! shuffle; pilots are spread evenly along each carrier and staggered across carriers. They have
//! the same sizes as the original's, so every speed level keeps its published rate.

use crate::dat::Bandwidth;
use crate::modes::{Modulation, SpeedLevel};
use crate::ofdm::{FrameMap, OfdmError};

/// Mask entry k describes symbol k + 2 in the original; the same first pilot symbol is kept.
const FIRST_PILOT_SYMBOL: usize = 2;

/// xorshift64*: small, fast, and identical everywhere, which is all an interleaver needs.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        // A zero state would stay zero.
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15 | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in 0..n (n > 0), without modulo bias.
    pub fn below(&mut self, n: u64) -> u64 {
        let zone = u64::MAX - u64::MAX % n;
        loop {
            let v = self.next_u64();
            if v < zone {
                return v % n;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Table {
    Info = 1,
    Channel = 2,
}

fn seed(bw: Bandwidth, level: u8, table: Table) -> u64 {
    let bw = match bw {
        Bandwidth::Hz500 => 500u64,
        Bandwidth::Hz2300 => 2300,
        Bandwidth::Hz2750 => 2750,
    };
    // "vnat" in ASCII, then the three keys.
    0x766E_6174_0000_0000 ^ bw << 16 ^ (level as u64) << 8 ^ table as u64
}

/// A pseudo-random permutation of 0..n.
pub fn permutation(n: usize, seed: u64) -> Vec<u16> {
    let mut p: Vec<u16> = (0..n as u16).collect();
    let mut rng = Rng::new(seed);
    for i in (1..n).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        p.swap(i, j);
    }
    p
}

/// Everything a PSK speed level needs to build and read frames.
#[derive(Debug, Clone)]
pub struct LevelTables {
    pub info_interleaver: Vec<u16>,
    pub channel_interleaver: Vec<u16>,
    pub map: FrameMap,
}

/// Pilots of each carrier: evenly spaced from symbol 2 to the end, shifted by a fraction of the
/// spacing per carrier, so that every symbol time carries some pilots.
pub fn pilot_grid(symbols: usize, carriers: usize, per_carrier: usize) -> Vec<Vec<bool>> {
    let mut grid = vec![vec![false; carriers]; symbols];
    let span = symbols.saturating_sub(FIRST_PILOT_SYMBOL);
    if per_carrier == 0 || span == 0 {
        return grid;
    }
    let spacing = span as f64 / per_carrier as f64;
    for c in 0..carriers {
        let shift = (c as f64 * 0.618_034).fract() * spacing;
        for j in 0..per_carrier {
            let s = FIRST_PILOT_SYMBOL + ((j as f64 * spacing + shift) as usize).min(span - 1);
            grid[s][c] = true;
        }
    }
    grid
}

/// Open tables for a differential PSK level (BPSK, QPSK, 8PSK) of a bandwidth.
pub fn open_tables(bw: Bandwidth, level: &SpeedLevel) -> Result<LevelTables, OfdmError> {
    let symbols = level.frame_symbols.unwrap_or(0) as usize;
    let carriers = level.carriers as usize;
    let shape = OfdmError::GridShape { symbols, carriers };
    if !matches!(level.modulation, Modulation::Bpsk | Modulation::Qpsk | Modulation::Psk8) {
        return Err(shape);
    }
    let per_carrier = level.pilots_per_carrier.ok_or(shape)? as usize;
    let map = FrameMap::from_pilots(pilot_grid(symbols, carriers, per_carrier))?;
    Ok(LevelTables {
        info_interleaver: permutation(level.info_bits as usize, seed(bw, level.level, Table::Info)),
        channel_interleaver: permutation(level.coded_bits as usize, seed(bw, level.level, Table::Channel)),
        map,
    })
}

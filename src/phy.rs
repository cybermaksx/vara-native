//! One OFDM differential-PSK frame, end to end: information bits to audio and back.
//!
//! This joins the existing transmit pieces (turbo encoder, channel interleaver, frame assembly,
//! OFDM) with their receive counterparts. It needs the level's tables, either the original's
//! (`dat::Record`) or the open ones (`tables::open_tables`). Synchronisation is not part of it:
//! `demodulate` expects audio that starts exactly at the frame's first sample.

use crate::dat::{Bandwidth, Record};
use crate::demod::{channel_deinterleave, differential_llrs};
use crate::frame::{assemble, channel_interleave, FrameError};
use crate::modes::{levels, Modulation, SpeedLevel};
use crate::ofdm::{FrameMap, Ofdm, OfdmError};
use crate::tables::{open_tables, LevelTables, Rng};
use crate::turbo::{coded_len, decode, encode, Decoded, TurboError};

/// Turbo iterations at most; decoding usually settles in 3 to 6.
pub const MAX_ITERATIONS: usize = 10;

#[derive(Debug, PartialEq, Eq)]
pub enum PhyError {
    NoSuchLevel { level: u8 },
    Ofdm(OfdmError),
    Frame(FrameError),
    Turbo(TurboError),
    InfoBits { expected: usize, got: usize },
}

impl From<OfdmError> for PhyError {
    fn from(e: OfdmError) -> Self {
        PhyError::Ofdm(e)
    }
}
impl From<FrameError> for PhyError {
    fn from(e: FrameError) -> Self {
        PhyError::Frame(e)
    }
}
impl From<TurboError> for PhyError {
    fn from(e: TurboError) -> Self {
        PhyError::Turbo(e)
    }
}

#[derive(Debug, Clone)]
pub struct PskFrame {
    pub level: SpeedLevel,
    tables: LevelTables,
    ofdm: Ofdm,
}

impl PskFrame {
    /// An OFDM DPSK level of `bw` with the open tables.
    pub fn open(bw: Bandwidth, level: u8) -> Result<PskFrame, PhyError> {
        let lv = *levels(bw).iter().find(|l| l.level == level).ok_or(PhyError::NoSuchLevel { level })?;
        let ofdm = Ofdm::for_level(&lv)?;
        Ok(PskFrame { level: lv, tables: open_tables(bw, &lv)?, ofdm })
    }

    /// Any OFDM DPSK level, given whole (such as `modes::control_level`), with the open tables.
    pub fn open_level(bw: Bandwidth, level: SpeedLevel) -> Result<PskFrame, PhyError> {
        let ofdm = Ofdm::for_level(&level)?;
        Ok(PskFrame { level, tables: open_tables(bw, &level)?, ofdm })
    }

    /// An OFDM DPSK level with the original's tables, read from its table files.
    pub fn from_record(level: SpeedLevel, record: &Record) -> Result<PskFrame, PhyError> {
        let ofdm = Ofdm::for_level(&level)?;
        let map = FrameMap::from_record(&level, record)?;
        let tables = LevelTables {
            info_interleaver: record.info_interleaver.clone(),
            channel_interleaver: record.channel_interleaver.clone(),
            map,
        };
        Ok(PskFrame { level, tables, ofdm })
    }

    /// The OFDM DPSK levels of a bandwidth: the ones this module can run.
    pub fn ofdm_dpsk_levels(bw: Bandwidth) -> Vec<u8> {
        levels(bw)
            .iter()
            .filter(|l| l.ofdm_bins().is_some() && matches!(l.modulation, Modulation::Bpsk | Modulation::Qpsk | Modulation::Psk8))
            .map(|l| l.level)
            .collect()
    }

    pub fn info_bits(&self) -> usize {
        self.level.info_bits as usize
    }

    /// Audio samples of one frame at 48 kHz.
    pub fn samples(&self) -> usize {
        self.ofdm.frame_symbols() * crate::ofdm::SYMBOL_LEN
    }

    /// One frame of audio. The reference symbol is drawn from `rng`, as the original does.
    pub fn modulate(&self, info: &[u8], rng: &mut Rng) -> Result<Vec<f64>, PhyError> {
        let k = self.info_bits();
        if info.len() != k {
            return Err(PhyError::InfoBits { expected: k, got: info.len() });
        }
        let coded = encode(info, &self.tables.info_interleaver, self.level.code_rate)?;
        let x = channel_interleave(&coded, &self.tables.channel_interleaver)?;
        let points = 1u64 << self.level.modulation.bits_per_symbol().unwrap_or(1);
        let reference: Vec<usize> = (0..self.level.carriers).map(|_| rng.below(points) as usize).collect();
        let grid = assemble(&self.level, &self.tables.map, &x, &reference)?;
        Ok(self.ofdm.modulate(&grid)?)
    }

    /// Information bits from one frame of audio that starts at the frame's first sample.
    pub fn demodulate(&self, audio: &[f64]) -> Result<Decoded, PhyError> {
        let grid = self.ofdm.demodulate(audio)?;
        let x = differential_llrs(&self.level, &self.tables.map, &grid)?;
        let k = self.info_bits();
        let n = coded_len(k, self.level.code_rate).ok_or(TurboError::UnsupportedRate(self.level.code_rate))?;
        let coded = channel_deinterleave(&x, &self.tables.channel_interleaver, n)?;
        Ok(decode(&coded, &self.tables.info_interleaver, self.level.code_rate, MAX_ITERATIONS)?)
    }
}

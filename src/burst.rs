//! Bursts of the open link: preamble, header frame, optional payload frame, back to back.
//!
//! `BurstTx` turns a header and payload into audio; `BurstRx` takes audio in any block sizes and
//! hands back every burst it finds, with its header and, if there was one, its payload.

use crate::airframe::{bits_to_bytes, bytes_to_bits, pack_payload, unpack_payload, FrameDataError, Header, FLAG_PAYLOAD, HEADER_BYTES};
use crate::dat::Bandwidth;
use crate::modes::control_level;
use crate::phy::{PhyError, PskFrame};
use crate::sync::{preamble, Detector, PREAMBLE_LEN};
use crate::tables::Rng;
use std::collections::BTreeMap;

/// RMS level of a burst on the sound card, full scale being 1. OFDM peaks run 10 to 12 dB over
/// RMS, so this leaves room before clipping.
pub const DEFAULT_TX_RMS: f64 = 0.125;

#[derive(Debug, Clone)]
pub struct Frames {
    pub bw: Bandwidth,
    control: PskFrame,
    payload: BTreeMap<u8, PskFrame>,
}

impl Frames {
    pub fn new(bw: Bandwidth) -> Result<Frames, PhyError> {
        let control = PskFrame::open_level(bw, control_level(bw))?;
        let payload = PskFrame::ofdm_dpsk_levels(bw).into_iter().map(|l| PskFrame::open(bw, l).map(|f| (l, f))).collect::<Result<_, _>>()?;
        Ok(Frames { bw, control, payload })
    }

    /// Payload levels available, slowest first.
    pub fn levels(&self) -> Vec<u8> {
        self.payload.keys().copied().collect()
    }

    pub fn payload_frame(&self, level: u8) -> Option<&PskFrame> {
        self.payload.get(&level)
    }

    /// Samples of a burst with or without a payload frame of `level`.
    pub fn burst_len(&self, level: Option<u8>) -> usize {
        PREAMBLE_LEN + self.control.samples() + level.and_then(|l| self.payload.get(&l)).map_or(0, |f| f.samples())
    }

    /// Longest burst there can be.
    pub fn max_burst_len(&self) -> usize {
        self.payload.keys().map(|&l| self.burst_len(Some(l))).max().unwrap_or(self.burst_len(None))
    }
}

#[derive(Debug, Clone)]
pub struct BurstTx {
    frames: Frames,
    rng: Rng,
    pub rms: f64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BurstError {
    Phy(PhyError),
    NoSuchLevel(u8),
    PayloadTooLong,
}

impl From<PhyError> for BurstError {
    fn from(e: PhyError) -> Self {
        BurstError::Phy(e)
    }
}

fn scale_to_rms(audio: &mut [f64], rms: f64) {
    let now = (audio.iter().map(|v| v * v).sum::<f64>() / audio.len().max(1) as f64).sqrt();
    if now > 0.0 {
        let k = rms / now;
        audio.iter_mut().for_each(|v| *v = (*v * k).clamp(-1.0, 1.0));
    }
}

impl BurstTx {
    pub fn new(frames: Frames, seed: u64) -> BurstTx {
        BurstTx { frames, rng: Rng::new(seed), rms: DEFAULT_TX_RMS }
    }

    pub fn frames(&self) -> &Frames {
        &self.frames
    }

    /// Audio of one burst. With a payload, `header.level` names its frame and `FLAG_PAYLOAD`
    /// is set here.
    pub fn burst(&mut self, header: &Header, payload: Option<&[u8]>) -> Result<Vec<f64>, BurstError> {
        let mut header = header.clone();
        let payload_frame = match payload {
            Some(data) => {
                header.flags |= FLAG_PAYLOAD;
                let f = self.frames.payload.get(&header.level).ok_or(BurstError::NoSuchLevel(header.level))?;
                let bytes = pack_payload(data, f.info_bits()).ok_or(BurstError::PayloadTooLong)?;
                Some((f.clone(), bytes))
            }
            None => {
                header.flags &= !FLAG_PAYLOAD;
                None
            }
        };
        let mut audio = preamble(self.frames.bw);
        let hb = header.to_bytes();
        audio.extend(self.frames.control.modulate(&bytes_to_bits(&hb, self.frames.control.info_bits()), &mut self.rng)?);
        if let Some((f, bytes)) = payload_frame {
            audio.extend(f.modulate(&bytes_to_bits(&bytes, f.info_bits()), &mut self.rng)?);
        }
        // The preamble is built at unit cell amplitude like the frames, so one scale fits all.
        scale_to_rms(&mut audio, self.rms);
        Ok(audio)
    }
}

/// A burst as received.
#[derive(Debug, Clone, PartialEq)]
pub struct Received {
    pub header: Header,
    /// `None` without a payload frame; `Some(Err)` when it did not decode.
    pub payload: Option<Result<Vec<u8>, FrameDataError>>,
    /// Absolute sample index just after the burst.
    pub end: u64,
    /// Preamble correlation, 0..1: a rough quality figure.
    pub strength: f64,
}

#[derive(Debug, Clone)]
pub struct BurstRx {
    frames: Frames,
    detector: Detector,
    buf: Vec<f64>,
    /// Absolute index of `buf[0]`.
    base: u64,
    /// Next lag to search from.
    search_from: u64,
    /// Headers that failed their check, for statistics.
    pub bad_headers: u64,
}

/// Audio kept behind the search point, for the peak search and a little slack.
const KEEP_BEHIND: u64 = 4096;

impl BurstRx {
    pub fn new(frames: Frames) -> BurstRx {
        let detector = Detector::new(frames.bw);
        BurstRx { frames, detector, buf: Vec::new(), base: 0, search_from: 0, bad_headers: 0 }
    }

    /// Absolute index of the next sample to be pushed.
    pub fn now(&self) -> u64 {
        self.base + self.buf.len() as u64
    }

    /// Skips `n` samples without listening (while transmitting): they count as silence.
    pub fn skip(&mut self, n: u64) {
        let end = self.now() + n;
        self.buf.clear();
        self.base = end;
        self.search_from = end;
    }

    /// Adds audio and returns the bursts completed by it.
    pub fn push(&mut self, audio: &[f64]) -> Vec<Received> {
        self.buf.extend_from_slice(audio);
        let mut out = Vec::new();
        loop {
            match self.detector.search(&self.buf, self.base, self.search_from) {
                Ok(found) => {
                    let start = found.frame_start();
                    let control_len = self.frames.control.samples() as u64;
                    if self.now() < start + control_len {
                        // Wait for the header frame; search again from this preamble then.
                        self.search_from = found.symbol_start;
                        break;
                    }
                    let i = (start - self.base) as usize;
                    let decoded = self.frames.control.demodulate(&self.buf[i..i + control_len as usize]);
                    let header = decoded
                        .ok()
                        .map(|d| bits_to_bytes(&d.bits))
                        .and_then(|b| Header::from_bytes(&b[..HEADER_BYTES.min(b.len())]).ok());
                    let Some(header) = header else {
                        self.bad_headers += 1;
                        self.search_from = found.symbol_start + 1;
                        continue;
                    };
                    let payload_frame = if header.has(FLAG_PAYLOAD) { self.frames.payload.get(&header.level) } else { None };
                    let mut end = start + control_len;
                    let mut payload = None;
                    if header.has(FLAG_PAYLOAD) {
                        match payload_frame {
                            Some(f) => {
                                let n = f.samples() as u64;
                                if self.now() < end + n {
                                    self.search_from = found.symbol_start;
                                    break;
                                }
                                let j = (end - self.base) as usize;
                                payload = Some(match f.demodulate(&self.buf[j..j + n as usize]) {
                                    Ok(d) => unpack_payload(&bits_to_bytes(&d.bits)),
                                    Err(_) => Err(FrameDataError::Length),
                                });
                                end += n;
                            }
                            None => payload = Some(Err(FrameDataError::Field)),
                        }
                    }
                    out.push(Received { header, payload, end, strength: found.strength });
                    self.search_from = end;
                }
                Err(next) => {
                    self.search_from = next;
                    break;
                }
            }
        }
        // Drop audio that no search can need again.
        let keep_from = self.search_from.saturating_sub(KEEP_BEHIND).max(self.base);
        let drop = (keep_from - self.base) as usize;
        if drop > 0 {
            self.buf.drain(..drop);
            self.base = keep_from;
        }
        out
    }
}

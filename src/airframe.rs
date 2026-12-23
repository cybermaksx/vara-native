//! What the open link puts in its frames: a fixed-size header in a control frame, and an
//! optional payload frame after it.
//!
//! This is vara-native's own air format, not the original's (whose headers are still unknown,
//! see doc/protocol.md). Every field is listed in doc/link.md.

use crate::control::is_callsign;

/// Bytes of a header, CRC included: `modes::CONTROL_INFO_BITS` / 8.
pub const HEADER_BYTES: usize = 32;
/// Version tag of this format; a receiver drops headers with any other.
pub const FORMAT: u8 = 0x4E; // 'N'
/// Room for a callsign with SSID, such as "ABCDEFG-15".
pub const CALL_BYTES: usize = 10;
/// Length prefix and CRC-32 around a payload.
pub const PAYLOAD_OVERHEAD: usize = 6;

/// CRC-32 (IEEE 802.3, reflected, init and final xor all ones).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Connect request, repeated until answered.
    Call = 1,
    /// Answer to a call.
    Accept = 2,
    /// Exchange during a link: data, acknowledgement or poll.
    Data = 3,
    /// Answer to a burst that carried `DISC`.
    DiscAck = 4,
}

impl Kind {
    fn from_u8(v: u8) -> Option<Kind> {
        match v {
            1 => Some(Kind::Call),
            2 => Some(Kind::Accept),
            3 => Some(Kind::Data),
            4 => Some(Kind::DiscAck),
            _ => None,
        }
    }
}

/// A payload frame follows this header.
pub const FLAG_PAYLOAD: u8 = 1;
/// The sender has more data queued.
pub const FLAG_MORE: u8 = 2;
/// The sender closes the link.
pub const FLAG_DISC: u8 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    pub from: String,
    pub to: String,
    /// Sequence number of the payload frame that follows, if any.
    pub seq: u8,
    /// Next payload sequence number the sender expects from the other side.
    pub ack: u8,
    pub flags: u8,
    /// Speed level of the payload frame.
    pub level: u8,
    /// Bandwidth in Hz / 10 (50, 230, 275); in a call, the one requested.
    pub bw_tenths: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDataError {
    Length,
    Crc,
    Format,
    Field,
}

fn put_call(out: &mut Vec<u8>, call: &str) {
    let mut field = [b' '; CALL_BYTES];
    for (d, s) in field.iter_mut().zip(call.bytes()) {
        *d = s.to_ascii_uppercase();
    }
    out.extend_from_slice(&field);
}

fn get_call(b: &[u8]) -> Result<String, FrameDataError> {
    let s = std::str::from_utf8(b).map_err(|_| FrameDataError::Field)?.trim_end().to_string();
    if is_callsign(&s) { Ok(s) } else { Err(FrameDataError::Field) }
}

impl Header {
    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    pub fn to_bytes(&self) -> [u8; HEADER_BYTES] {
        let mut v = Vec::with_capacity(HEADER_BYTES);
        v.push(FORMAT);
        v.push(self.kind as u8);
        put_call(&mut v, &self.from);
        put_call(&mut v, &self.to);
        v.extend([self.seq, self.ack, self.flags, self.level]);
        v.extend(self.bw_tenths.to_be_bytes());
        v.resize(HEADER_BYTES - 4, 0);
        let crc = crc32(&v);
        v.extend(crc.to_be_bytes());
        v.try_into().expect("header size")
    }

    pub fn from_bytes(b: &[u8]) -> Result<Header, FrameDataError> {
        if b.len() != HEADER_BYTES {
            return Err(FrameDataError::Length);
        }
        let (body, crc) = b.split_at(HEADER_BYTES - 4);
        if crc32(body).to_be_bytes() != crc {
            return Err(FrameDataError::Crc);
        }
        if body[0] != FORMAT {
            return Err(FrameDataError::Format);
        }
        let kind = Kind::from_u8(body[1]).ok_or(FrameDataError::Field)?;
        let calls = 2 + 2 * CALL_BYTES;
        Ok(Header {
            kind,
            from: get_call(&body[2..2 + CALL_BYTES])?,
            to: get_call(&body[2 + CALL_BYTES..calls])?,
            seq: body[calls],
            ack: body[calls + 1],
            flags: body[calls + 2],
            level: body[calls + 3],
            bw_tenths: u16::from_be_bytes([body[calls + 4], body[calls + 5]]),
        })
    }
}

/// Largest payload a frame of `info_bits` can carry.
pub fn payload_capacity(info_bits: usize) -> usize {
    (info_bits / 8).saturating_sub(PAYLOAD_OVERHEAD)
}

/// Payload bytes in a frame of `info_bits`: length (2 bytes), data, CRC-32 over both, zero fill.
pub fn pack_payload(data: &[u8], info_bits: usize) -> Option<Vec<u8>> {
    if data.len() > payload_capacity(info_bits) {
        return None;
    }
    let mut v = (data.len() as u16).to_be_bytes().to_vec();
    v.extend_from_slice(data);
    let crc = crc32(&v);
    v.extend(crc.to_be_bytes());
    v.resize(info_bits / 8, 0);
    Some(v)
}

pub fn unpack_payload(frame: &[u8]) -> Result<Vec<u8>, FrameDataError> {
    let len = u16::from_be_bytes([*frame.first().ok_or(FrameDataError::Length)?, *frame.get(1).ok_or(FrameDataError::Length)?]) as usize;
    let end = 2 + len;
    let crc = frame.get(end..end + 4).ok_or(FrameDataError::Length)?;
    if crc32(&frame[..end]).to_be_bytes() != crc {
        return Err(FrameDataError::Crc);
    }
    Ok(frame[2..end].to_vec())
}

/// Bits, first bit of each byte the most significant; length a multiple of 8 is not required.
pub fn bytes_to_bits(bytes: &[u8], bits: usize) -> Vec<u8> {
    (0..bits).map(|i| bytes.get(i / 8).map_or(0, |b| (b >> (7 - i % 8)) & 1)).collect()
}

pub fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8).filter(|c| c.len() == 8).map(|c| c.iter().fold(0u8, |acc, &b| acc << 1 | (b & 1))).collect()
}

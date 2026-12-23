# What is publicly known about the original's air format

A survey, December 2026, of public sources on how VARA HF frames look on the
air, set against the open points of [protocol.md](protocol.md) section 7. It
is a reading list and a plan, not a specification: every claim below is the
source's, and none is confirmed by this project's own tests yet. No code was
taken from any of these sources.

## Sources

| Source | What it is | Weight |
|---|---|---|
| [VARA HF Modem Specification, rev. 2.0.0, 2018](https://sbcara.org/wp-content/uploads/2025/08/VARA-Specification.pdf) (also [rev. Oct 2017](https://hobbydocbox.com/Radio/118708479-Vara-hf-modem-specification-revision-oct30-2017-jose-alberto-nieto-ros-ea5hvk.html)) | The original author's description of version 2 | Authoritative for 2018; the current 4.x waveform differs (49/59/11 carriers, 46 levels, FSK and single-carrier levels) |
| [VARA Protocol Native TNC Commands, Feb 2022](https://github.com/n8jja/Pat-Vara) (PDF in that repository) | The author's command list for ports 8300/8301 | Authoritative; implemented in `src/control.rs` |
| [Pat-Vara](https://github.com/n8jja/Pat-Vara) | PAT's VARA client, MIT | How a real client uses the ports; used for PAT compatibility |
| [Signal Identification Wiki: VARA HF](https://www.sigidwiki.com/wiki/VARA_HF) | Level table and carrier counts per bandwidth | Agrees with `src/modes.rs` |
| [Reverse Engineering VARA FM, part 1: connection request](https://www.qsl.net/kb9mwr/files/ham/Reverse%20Engineering%20VARA%20FM%20Part%201%20%E2%80%93%20Connection%20Request.pdf) (themodernham.com, April 2026, archived) | Black-box and memory analysis of one VARA FM frame | Detailed but self-described as "may not be 100% accurate"; FM, not HF |
| [vara-by-ear](https://www.rtl-sdr.com/vara-by-ear-an-open-source-vara-hf-decoder-that-works-out-its-own-seeds-and-tables-from-the-signal/) (rtl-sdr.com, Nov 30 2026; code on GitHub, MIT, Python) | Receive-only open decoder of VARA HF, all level families | The strongest evidence that the HF format is fully recoverable from the signal alone |

Not read: the vara-by-ear README itself (the fetch service was rate-limited);
only the rtl-sdr.com article about it was read.

Related open modems, not compatible with the original: ardopcf, FreeDATA, and
Mercury (Rhizomatica's HERMES suite, announced 2026).

## What the sources say, by open point

**Reference phases and seeds (open point 8, settled here as "random").**
The VARA FM write-up says the per-carrier reference phases of the connect frame
come from Visual Basic 6's random number generator, seeded with 43.
vara-by-ear "tries all 65,536 possible seed states against the audio and keeps
the one where the pilot tones align", then generates "the interleavers, hop
patterns, and whitening" from the recovered seeds. Together these suggest that
the original draws much of its per-frame randomness, and possibly its tables,
from a small seeded generator. *Test:* reproduce VB6's `Rnd` (a published
24-bit linear congruential generator) and check whether seed 43, or any of the
65,536 states, regenerates this project's real-table interleavers
(`tests/dat_records.rs` with `VARA_DIR`). If it does, the tables need not be
read from the user's copy at all.

**Scrambling (open point 10).** The FM write-up describes a fixed XOR
sequence over the frame bits before FEC; vara-by-ear calls it "whitening"
generated from a seed. Both put it before the turbo encoder, which matches
section 4.3's placement.

**FEC (section 4.3).** The FM write-up describes two 8-state convolutional
encoders in parallel, the second behind an interleaver, each terminated with a
3-step tail of 4 bits, 12 bits in all: the same structure as `src/turbo.rs`.
It also describes a second shuffle after the encoder: this project's channel
interleaver.

**Frame CRC (open point 1).** For the VARA FM connect frame: CRC-16 with
polynomial 0x1021, initial value 0xFFFF, final XOR 0xFFFF, big-endian, over
the frame minus the CRC. That is not the table files' CRC of section 1, so the
two need not share an algorithm. The 2018 HF specification gives data blocks
"1 control byte (changeover) and a 2-byte CRC16".

**Callsigns and headers (open point 11).** FM connect frame, 39 bytes: plain
ASCII callsigns padded to 7 characters, the SSID as one byte, two digipeater
fields, four control bytes of unknown meaning (`00 08 07 00` in every test),
CRC. The HF frames are not described anywhere public that was read.

**Preamble and synchronisation (section 4.7).** The 2018 HF specification
describes no separate preamble: synchronisation comes from 4 pilots per carrier
spread over the frame. The FM write-up describes a lead-in of 21 symbols of
pseudo-random phases at half amplitude, then the data symbols, and the whole
sent twice. Both fit what section 4.6 found for FSK ("lead-in of random
symbols"). The current 4.x HF lead-in is unknown.

**ACK frames.** The 2018 specification: ACKs are FSK, 2 × 31 symbols at 37.5
baud on two parallel 48-tone streams, 842 ms, with types START, ACK1, ACK2
(speed up), ACK3 (speed down), NACK, BREAK (changeover), REQ, QRT, and codes
that differ per session. The two service grids of open point 4 (11 × 50 and
2 × 450) may be their 4.x successors.

**Timing.** The 2018 specification: frequency offset up to 50 Hz tolerated,
drift below 0.5 Hz/s, PTT keying delay up to 100 ms handled; data frames are
acknowledged one by one with ISS and IRS swapping roles, which matches the
call cycle already in `src/session.rs`.

## What still needs recordings

The public sources do not settle the 4.x HF header layout, the call frame,
the ACK frames' contents, the lead-in, or the scrambling sequence bit for bit.
The cheapest way to settle them, without touching the original's code:

1. Run two copies of the original under Wine joined by a virtual audio cable
   (or two sound cards), and record the audio at 48 kHz.
2. Drive them from a small client over port 8300/8301 with known payloads:
   all zeros, all ones, counters, single bytes, each at fixed bandwidths with
   `COMPRESSION OFF`, so the payload is known bit for bit.
3. Capture the TCP traffic at the same time, for the command-channel timing.
4. Use `src/ofdm.rs` and the real tables to demodulate those recordings and
   test each claim above in turn: scrambler first (known payload), then the
   frame header and CRC, then the call and ACK frames.

Such recordings, made by the user from their own licensed copy, are what the
README already asks contributors for. A public off-air sample (42 s on 40 m)
ships with vara-by-ear and could serve for a first look at the lead-in and the
ACK frames.

## Licensing note

Interoperating with a protocol is not the same as redistributing its
implementation. This project keeps to: descriptions in its own words, tests
against the user's own installed copy, no tables, binaries or decompiled code
in the repository, and nothing that touches the original's registration.
vara-by-ear's MIT code could legally be studied, but this project has not
done so and documents what it learns from the signal instead.

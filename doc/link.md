# The open link

vara-native's own radio protocol, so that two vara-native stations can carry
Winlink and chat traffic between them today, before the original's air format
is understood. **It does not interoperate with the original VARA on the air.**
Applications see the same command and data ports either way, so PAT and other
VARA clients work unchanged.

Everything here can be rebuilt from this repository alone: no third-party
tables, no recordings.

## Running it

```sh
# A station with a sound card interface and a serial PTT line
vara-native --audio alsa:plughw:1,0 --ptt rts:/dev/ttyUSB0

# PTT through hamlib (rigctld -m <model> -r /dev/ttyUSB0 running)
vara-native --audio alsa:plughw:1,0 --ptt rigctld:127.0.0.1:4532

# Raw audio on standard input and output (48 kHz, mono, S16_LE), for pipelines and tests
arecord -q -t raw -f S16_LE -c 1 -r 48000 | vara-native --capture - --playback - | aplay -q -t raw -f S16_LE -c 1 -r 48000
```

`--tx-level` sets the transmit RMS in dB below full scale (default 18 dB, which
leaves room for OFDM peaks). Set the radio's input so that this does not drive
ALC. Without `--audio`/`--capture`, vara-native runs only its command and data
ports, as before, and calls go unanswered.

Both stations must use the same bandwidth (`BW500`, `BW2300`, `BW2750`): each
bandwidth has its own preamble and carriers. The calling station's request is
carried in the call, and the answering station follows it.

### Two stations on one computer

`tools/loopback.py` starts two modems with their audio on pipes and carries
each one's output to the other's input at real time, with optional noise:

```sh
cargo build --release
tools/loopback.py target/release/vara-native --snr 12     # A: 8300/8301, B: 8400/8401
```

Checked this way with PAT 1.1.0 on both sides (`varahf`, `?p2p=true`, one PAT
with `--listen varahf`): the two stations connected in about one second and
exchanged two Winlink messages (3.6 kB compressed, one with an attachment) at
12 dB SNR in 57 s, then disconnected cleanly. `tests/radio.rs` runs the same
setup, without PAT, on every `cargo test`.

## Bursts

Every transmission is one burst:

| Part | Length at 2300 Hz | Content |
|---|---|---|
| Preamble | 2176 samples, 45 ms | cyclic prefix + one known OFDM symbol twice |
| Header frame | 8 symbols, 192 ms | 32-byte header, QPSK, turbo code rate 1/2 |
| Payload frame (optional) | 149 symbols, 3.58 s | one frame of a speed level (QPSK or 8PSK) |

All frames use the OFDM symbol of the original's levels (48 kHz, 1024 + 128
samples, 46.875 Hz carrier spacing) and the open tables (`src/tables.rs`).

**Preamble** (`src/sync.rs`): known QPSK cells on the bandwidth's carriers. The
receiver correlates its input with the analytic form of the symbol by FFT
(overlap-save), normalised by the input energy, so carrier phases and levels
after the radio path do not matter. A lag counts when both it and the lag one
symbol later correlate above 0.22; the best such lag near the first crossing
is the burst's timing. Timing only has to fall inside the cyclic prefix,
because differential detection removes a constant phase.

**Header frame**: a level of its own (level 0): the carriers of the
bandwidth's most robust OFDM level, one reference symbol, one pilot per carrier
and just enough symbols for 256 information bits: 8 symbols at 2300 Hz, 7 at
2750 Hz, 26 at 500 Hz.

**Header** (`src/airframe.rs`), 32 bytes:

| Bytes | Field |
|---|---|
| 0 | format, `0x4E` |
| 1 | kind: 1 call, 2 accept, 3 data, 4 disconnect acknowledgement |
| 2–11 | from: callsign, ASCII, space-padded |
| 12–21 | to |
| 22 | seq: sequence number of the payload frame that follows |
| 23 | ack: next sequence number expected from the other side |
| 24 | flags: 1 payload follows, 2 more data queued, 4 disconnect |
| 25 | speed level of the payload frame |
| 26–27 | bandwidth in Hz / 10 (50, 230, 275), big-endian |
| 28–31 | CRC-32 (IEEE) of bytes 0–27, big-endian |

**Payload frame**: length (2 bytes), data, CRC-32 of both, zero fill to the
level's information bits. At 2300 Hz a frame carries 893 bytes at level 10 up
to 2153 bytes at level 14.

## Protocol (`src/link.rs`)

Half duplex, stop and wait, driven by the calling station (master):

1. **Call.** `CONNECT` sends a call burst every 4.0 s (`WINLINK SESSION`) or
   4.6 s (`P2P SESSION`), 15 times at most. A station with `LISTEN ON` whose
   `MYCALL` list holds the called callsign reports `PENDING` and
   `CONNECTED <caller> <called> <bw>`, and answers with an accept burst. The
   caller reports `CONNECTED` when it hears the accept. A lost accept is sent
   again when the next call arrives.
2. **Exchange.** The master sends a data burst; the slave answers every master
   burst with one of its own, 200 ms after hearing it. A burst carries a
   payload frame when its sender has data, and always the acknowledgement of
   the other side's last payload. A payload is sent again until acknowledged;
   duplicates are recognised by sequence number. `BUFFER n` reports the bytes
   not yet acknowledged.
3. **Idle.** When neither side has data, the master polls: after 0.5 s, then
   doubling to 8 s. New data from either application brings the next burst
   back at once (the slave's data rides on its answer to the next poll).
4. **Loss.** A master burst left unanswered for the longest burst plus 1.2 s is
   sent again, up to 10 times, then the link is dropped. If only the ACK was
   lost, the receiver has already delivered the entire payload. A timeout retry
   therefore keeps the same bytes and uses the previous level if they do not
   fit at the lower one. A reply that still requests the same sequence number
   allows a shorter retry. A slave that hears nothing for 90 s drops the link.
5. **Speed.** Each sender starts at its bandwidth's most robust level (QPSK,
   rate 1/2), goes one level up after two payloads acknowledged at the first
   try, and one down after each retransmission. The header names the level.
6. **Disconnect.** `DISCONNECT` lets the queue drain, then the next burst
   carries the disconnect flag; the other side answers with a disconnect
   acknowledgement and both report `DISCONNECTED`. `ABORT` ends the link at
   once on this side; the other side times out.

Received bytes reach the data port before the `DISCONNECTED` that follows them.

## Tested (`tests/burst.rs`, `tests/link.rs`, `tests/radio.rs`)

- Bursts found in long noisy streams pushed in uneven blocks, in all three
  bandwidths, with and without payloads; no detection in 10 s of noise.
- Two stations: call, data both ways, disconnect from either side; an
  unanswered call gives up after 15 attempts at 60 s; calls for other
  callsigns are ignored; lost bursts in both directions (the first accept
  included) are recovered with the data complete and in order; delivery
  through noise about 6 dB below the signal; `ABORT`.
- The binary itself with its audio on pipes, driven over its TCP ports.

## Not done yet

- Busy-channel detection (`BUSY ON` is never sent).
- `CQFRAME`, `CHAT ON` timing, `SN` reports, CW identification.
- Frequency-offset correction: differential detection tolerates a few hertz,
  not tens.
- QAM, FSK and single-carrier levels on the air; compression of the payload.

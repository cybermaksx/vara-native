# vara-native

A native, independent implementation of the VARA HF radio-data protocol for Linux.

**Status:** work in progress. Two vara-native stations can now connect and carry
Winlink traffic between each other over their own open radio protocol, with PAT
on both ends (see [doc/link.md](doc/link.md)). Talking to the original VARA on
the air is still out of reach. The table formats, speed levels, turbo encoder,
constellations, OFDM and FSK structure and the command channel for an
unanswered call are implemented and tested; synchronisation, frame headers and
the session protocol are not yet known, so it does not talk to a real station
yet (see [Roadmap](#roadmap)).
**License:** [GPL-3.0-or-later](LICENSE). **Not affiliated with the original VARA author.**

---

## What is this?

VARA HF is a well-known data-over-radio protocol used throughout the amateur
radio world, most prominently as the transport behind [Winlink](https://www.winlink.org)
email gateways. Until now, the only available modems implementing it have been
Windows/Mac applications, commonly run on Linux through an emulation layer.

**vara-native is a from-scratch Linux implementation of the same protocol.**
Its goal: plug-and-play compatibility with the existing ecosystem —
PAT, LinBPQ and other VARA-aware clients — with no emulation,
no GUI dependencies, and no Windows audio stack.

One day it should run on anything with an ALSA device and a TCP stack —
a Raspberry Pi at a remote field station, a headless gateway box, a tiny
single-board computer on emergency power.

## Why

Radio email — sending and receiving mail over shortwave or VHF radio when the
internet is unavailable, unreachable, or destroyed — is one of the most useful
and humbling corners of amateur radio. Sailors cross oceans with it.
Emergency coordinators depend on it when cellular networks go down. Daily
volunteers practice with it before they ever need it.

Today this only works as well as it does because of dedicated, proprietary
software. There is real value in having a **native, open, auditable
implementation** of the protocol it speaks:

- **Runs anywhere Linux runs**, including ARM and headless systems. No
  emulation layer between the modem and the sound device.
- **Integrates like a service**, not like a desktop app: a modem that comes
  up at boot, is scriptable, script-drivable, and observable.
- **Fits the ecosystem** by speaking to the ports and clients everyone
  already uses (command channel `8300`, data channel `8301`).
- **Can be studied, extended, and taught from.** A protocol this important
  deserves a readable, open description and an honest reference design.

## Philosophy

This project is built on a few deliberate commitments.

### 1. Interoperability over imitation

The goal is not to look like the original — the goal is to **interoperate**
with it on the air, byte for byte, and to do so by understanding what the
protocol *does*, not by copying anything it *is*. Every behavior is described
first in plain language (see the `doc/` directory), and the code
is written against that description. The specification is the shared language;
the implementation follows from it.

### 2. Layers, honestly separated

The protocol is naturally layered, and the codebase mirrors that exactly:

| Layer | Responsibility | State |
|---|---|---|
| **Control plane** | TCP `8300` session command language (`WINLINK SESSION`, `CONNECT`, `ABORT`, `BW…`, …) | full published command set answered (`OK`/`WRONG`, `VERSION`); PAT starts and dials against it |
| **Transport plane** | TCP `8301` data: a plain byte stream, no framing; queue length reported as `BUFFER n` on `8300` | port served, bytes queued and reported |
| **Session** | Callsign hashing, bandwidth negotiation, retry cycles, connect/ACK/NACK state machine | retry cycle of an unanswered call done; the rest open |
| **PHY** | Speed levels, scrambling, FEC, interleaving, pilots, modulation (FSK, BPSK/QPSK/8PSK, 16/32QAM), OFDM | frame structure done for all but QAM; scrambling, symbol shape, sync, preamble and headers open |
| **Audio** | ALSA capture/playback, PTT (CAT / VOX / GPIO) | ALSA via `arecord`/`aplay`, raw pipes; PTT by VOX, rigctld, serial RTS/DTR |
| **Open link** | vara-native's own preamble, headers and ARQ, for vara-native ↔ vara-native | working; PAT ↔ PAT tested over simulated audio |

Each layer is testable in isolation. The command and data planes can be
verified against real clients long before the DSP exists; each PHY construct
— cyclic prefix length, subcarrier spacing, per-level frame maps — is stated
as a checkable assertion that a recording either confirms or refutes.

### 3. Honest about what data is what

The modem needs a small set of fixed tables (interleavers, frame maps).
A modem implementation should not ship data it cannot explain, so this
repository ships **parsers, not tables**:

- The format of each table is documented in `doc/protocol.md`, down to
  every word of the files.
- The tables are read directly from a copy of the original software
  **that the user obtains and licenses independently**; the parser checks
  their size and checksum before use.
- The tables themselves are never committed or redistributed.

This keeps the repository fully self-describing, and gives every user a
legitimate, self-service path to a working setup. (This project does not
touch the original software's licensing and contains nothing that unlocks or
bypasses it. Registering the original software remains a matter between its
users and its author.)

### 4. Small, boring, readable

Radio code is failure code — it runs at 3 a.m. in an emergency shelter, on a
boat, on a battery. So: no framework, no cleverness, no hidden threads.
Rust with no external crates, synchronous where possible, every module
independently testable, every protocol constant named rather than magicked.
Boring is a feature: on a bad night, you want boring.

### 5. Respect upstream

This project exists only because the original author created the protocol and
kept improving it for years. That deserves explicit respect:

- It is an *independent, compatible implementation*, not a replacement claim
  or a fork of anyone's code.
- It does not circumvent licensing, does not redistribute anyone else's
  work, and says so plainly wherever someone might reasonably wonder.
- If you like what VARA does over the air, do what makes it possible —
  support the original author and register the original software when you
  want its full performance for your own station.

## Usage

What runs today — the command and data ports, without radio:

```sh
cargo run -- --bind 127.0.0.1:8300           # data port on 8301 (see --help)
# in another terminal: a call that is never answered, with the original's timing
printf 'CONNECT N0CALL N1CALL\r' | nc 127.0.0.1 8300
```

PAT can be pointed at it as at the original (`"varahf": {"addr": "127.0.0.1:8300"}`): it
starts, queries the version and dials; with no radio yet, the call goes unanswered and PAT
reports a connect timeout after the usual 15 attempts.

The test suite:

```sh
cargo test                                   # self-contained; real-file tests show as ignored
VARA_DIR=/path/to/installed/VARA cargo test -- --include-ignored   # also checks the real table files
```

With a radio (the open link, between vara-native stations):

```sh
vara-native --audio alsa:plughw:1,0 --ptt rts:/dev/ttyUSB0
vara-native --audio alsa:plughw:1,0 --ptt rigctld:127.0.0.1:4532
tools/loopback.py target/release/vara-native --snr 12   # two stations on one computer
```

## Roadmap

Done:

- **Table files** — loader with checksum, record by record (`src/dat.rs`).
- **Speed levels** — all 46 levels of the three bandwidths, with frame
  payload, exact symbol rates and code rates; they reproduce every published
  net rate (`src/modes.rs`).
- **Turbo encoder** — constituent code, puncturing, tail (`src/turbo.rs`).
- **Constellations and frame cells** — constellations, channel
  interleaving, differential PSK frames (`src/mapping.rs`, `src/frame.rs`).
- **OFDM** — modulation and demodulation at 48 kHz, frame pilot maps
  (`src/fft.rs`, `src/ofdm.rs`).
- **FSK** — hopped tone sequence (`src/fsk.rs`).
- **Command channel** — line codec, the full published command set (`OK`/`WRONG`,
  `VERSION`, `MYCALL`, `LISTEN`, `P2P SESSION`, …), unanswered-call state machine with the
  original's timing (`src/control.rs`, `src/session.rs`).
- **Data port** — 8301 served next to 8300, bytes queued and reported as `BUFFER`
  (`src/server.rs`).

- **Receiver for OFDM DPSK frames** — differential soft demapping and a
  max-log-MAP turbo decoder, tested against the transmitter over noise and a
  fading two-path channel, with measured BER (`src/demod.rs`, `src/phy.rs`,
  `doc/receiver.md`).
- **Open tables** — interleavers and pilot maps generated in the open, so two
  vara-native stations need no third-party files (`src/tables.rs`).

- **Open link** — preamble and burst detection, header and payload frames,
  call/accept, stop-and-wait ARQ with speed adaptation, disconnect
  (`src/sync.rs`, `src/burst.rs`, `src/airframe.rs`, `src/link.rs`,
  `doc/link.md`).
- **Audio and PTT** — ALSA through alsa-utils, raw pipes, rigctld, serial
  RTS/DTR (`src/audio.rs`).

Next:

1. **Scrambling**, **coherent QAM frames** and **FSK/single-carrier audio**.
2. **Frequency-offset correction** and busy-channel detection for the open link.
3. **Preamble, frame headers, session protocol** — these need recordings of
   the original on the air; they are what makes real interoperability.
4. **The original's session over the air**, once its frames are understood.
5. **Audio + PTT**, packaging for Raspberry Pi / Debian, headless init script.

Open points are listed, with what would settle them, at the end of
`doc/protocol.md`.

Contributions welcome — especially: **audio recordings and TCP captures of
real VARA sessions** (they settle most open points), test vectors, and
documentation improvements.

## Repository map

```text
doc/protocol.md   protocol description; every observation names the test that pins it
doc/receiver.md   receive chain and measured bit error rates
doc/link.md       the open link: bursts, headers, protocol, how to run two stations
tools/loopback.py two modems on one computer, joined by a simulated radio path
doc/air-format-research.md  public sources on the original's air format, and a recording plan
doc/glossary.md   project and radio terms
src/              implementation, one module per layer
tests/            tests per module; real-file tests are ignored unless VARA_DIR is set and --include-ignored given
```

## Contributors

See the [project contributors](https://github.com/cybermaksx/vara-native/graphs/contributors).
OpenAI Codex contributed fixes and regression tests for retransmissions,
PTT release and keepalive timing.

## Acknowledgements

- The original VARA author, EA5HVK, for years of quiet, sustained work on a
  protocol that a great many stations quietly depend on.
- The Winlink development team for the ecosystem that makes radio email real.
- The Linux amateur radio community that has kept this use case alive on
  unsupported platforms for years.

---

*vara-native is an independent project, not endorsed by or affiliated with
the original VARA software or its author, and it contains no code from it.
"VARA" is used nominatively to identify the protocol with which this project
interoperates.*

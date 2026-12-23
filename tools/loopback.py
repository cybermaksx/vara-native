#!/usr/bin/env python3
"""Two vara-native modems on one computer, joined by a simulated radio path.

Starts two vara-native processes with audio on pipes and carries each one's output to the
other's input, block by block at real time, with optional noise. Point one application (PAT,
for instance) at each modem's ports, and they can talk as over the air.

    tools/loopback.py target/release/vara-native --a-port 8300 --b-port 8400 --snr 10

Station A gets ports 8300/8301, station B 8400/8401. Standard library only.
"""
import argparse, math, os, random, struct, subprocess, sys, time

BLOCK = 480          # samples per step: 10 ms at 48 kHz
FMT = "<%dh" % BLOCK


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("binary")
    p.add_argument("--a-port", type=int, default=8300)
    p.add_argument("--b-port", type=int, default=8400)
    p.add_argument("--snr", type=float, default=None, help="in-band SNR (3 kHz) in dB; no noise if left out")
    p.add_argument("--speed", type=float, default=1.0, help="faster than real time if > 1")
    args = p.parse_args()

    def start(port):
        return subprocess.Popen(
            [args.binary, "--bind", f"127.0.0.1:{port}", "--capture", "-", "--playback", "-"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)

    a, b = start(args.a_port), start(args.b_port)
    # A burst's RMS is 1/8 of full scale by default; noise is white over 24 kHz.
    sigma = None
    if args.snr is not None:
        sigma = 0.125 / 10 ** (args.snr / 20) * math.sqrt(24000 / 3000) * 32767

    silence = bytes(2 * BLOCK)
    to_a, to_b = silence, silence
    step = BLOCK / 48000 / args.speed
    t = time.monotonic()
    try:
        while True:
            a.stdin.write(noisy(to_a, sigma))
            b.stdin.write(noisy(to_b, sigma))
            out_a = read_exact(a.stdout, 2 * BLOCK)
            out_b = read_exact(b.stdout, 2 * BLOCK)
            if out_a is None or out_b is None:
                break
            to_a, to_b = out_b, out_a
            t += step
            delay = t - time.monotonic()
            if delay > 0:
                time.sleep(delay)
    except (BrokenPipeError, KeyboardInterrupt):
        pass
    finally:
        for proc in (a, b):
            proc.kill()


def read_exact(stream, n):
    buf = b""
    while len(buf) < n:
        chunk = stream.read(n - len(buf))
        if not chunk:
            return None
        buf += chunk
    return buf


def noisy(block, sigma):
    if sigma is None:
        return block
    s = struct.unpack(FMT, block)
    return struct.pack(FMT, *(max(-32768, min(32767, int(v + random.gauss(0, sigma)))) for v in s))


if __name__ == "__main__":
    sys.exit(main())

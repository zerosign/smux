#!/usr/bin/env python3
"""
High-precision Asciicast PTY Stream Replayer for Multiplexer Benchmarking.
Streams recorded TUI events (CSI sequences, TrueColor, floating windows) into stdout/PTY.
"""

import sys
import json
import time
import argparse

def main():
    parser = argparse.ArgumentParser(description="Deterministic Asciicast Stream Replayer")
    parser.add_argument("--file", "-f", required=True, help="Path to .cast file")
    parser.add_argument("--speed", "-s", type=float, default=0.0, help="Playback speed multiplier (0 = max burst speed)")
    parser.add_argument("--max-idle", "-i", type=float, default=0.05, help="Cap max idle pause between events in seconds")
    parser.add_argument("--silent", action="store_true", help="Do not print summary to stderr")
    args = parser.parse_args()

    total_bytes = 0
    event_count = 0
    t0 = time.perf_counter()

    with open(args.file, "r", encoding="utf-8", errors="replace") as f:
        # First line is header
        header_line = f.readline()
        
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                ev = json.loads(line)
            except Exception:
                continue

            if len(ev) >= 3 and ev[1] == "o":
                delay = ev[0]
                if args.speed > 0:
                    effective_delay = min(delay / args.speed, args.max_idle)
                    if effective_delay > 0.0001:
                        time.sleep(effective_delay)
                
                raw_bytes = ev[2].encode("utf-8")
                sys.stdout.buffer.write(raw_bytes)
                sys.stdout.buffer.flush()
                total_bytes += len(raw_bytes)
                event_count += 1

    elapsed = time.perf_counter() - t0
    if not args.silent:
        sys.stderr.write(
            f"[replayer] Streamed {event_count} events ({total_bytes / 1024:.1f} KB) in {elapsed:.3f}s "
            f"({(total_bytes / (1024 * 1024)) / elapsed:.2f} MB/s)\n"
        )

if __name__ == "__main__":
    main()

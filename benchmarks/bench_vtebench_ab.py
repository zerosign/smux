#!/usr/bin/env python3
"""
A/B vtebench-through-smux regression harness (docs/61 Phase 3 for the vtebench suite).

Runs the vtebench stdout-stream suite INSIDE each given smux binary under an
identical PTY + drain loop, captures per-sample timings via vtebench's --dat
file (out-of-band from the tested stream), and reports median deltas + a
PASS/FAIL verdict per benchmark against --threshold (exit code 1 on breach,
so this is usable with `git bisect run` and hooks).

Usage:
  python3 bench_vtebench_ab.py --base /path/to/smux-before --opt /path/to/smux-after \
      [--runs 3] [--max-secs 3] [--warmup 1] [--threshold 10]
"""

import argparse
import csv
import fcntl
import os
import pty
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_VTEBENCH = os.path.expanduser(
    "~/Repositories/devtool/console/vtebench/target/release/vtebench"
)
DEFAULT_BENCHDIR = os.path.expanduser("~/Repositories/devtool/console/vtebench/benchmarks")
RESULTS_DIR = os.path.join(HERE, "results")
COLS, ROWS = 227, 80


def set_winsize(fd: int, rows: int, cols: int):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


def short_label(binary: str) -> str:
    """binary filename + git commit of its containing repo, when available."""
    d = os.path.dirname(os.path.dirname(os.path.abspath(binary)))
    try:
        h = subprocess.run(
            ["git", "-C", d, "rev-parse", "--short", "HEAD"],
            capture_output=True, text=True, timeout=5,
        ).stdout.strip()
    except Exception:
        h = ""
    return f"{os.path.basename(binary)}@{h}" if h else os.path.basename(binary)


def run_vtebench_in_smux(binary: str, vtebench: str, benchdir: str, dat_path: str,
                         max_secs: float, warmup: int, timeout: float) -> int:
    """Spawn smux on a PTY with SHELL=vtebench wrapper; drain host output at
    full speed; return smux exit code. Benchmark stream flows
    child PTY -> smux parse/grid/diff -> host PTY (drained here)."""
    wrapper = tempfile.NamedTemporaryFile(
        "w", prefix="vtebench_ab_", suffix=".sh", delete=False
    )
    wrapper.write(
        "#!/bin/sh\n"
        f"exec {vtebench} -b {benchdir} --max-secs {max_secs} --warmup {warmup} "
        f"--silent --dat {dat_path}\n"
    )
    wrapper.close()
    os.chmod(wrapper.name, 0o755)

    master, slave = pty.openpty()
    set_winsize(slave, ROWS, COLS)
    set_winsize(master, ROWS, COLS)

    env = os.environ.copy()
    env["SHELL"] = wrapper.name
    env["TERM"] = "xterm-256color"
    env["SMUX_SOCK"] = f"/tmp/smux_vab_{os.getpid()}_{time.time_ns()}.sock"

    t0 = time.perf_counter()
    proc = subprocess.Popen(
        [binary], stdin=slave, stdout=slave, stderr=subprocess.DEVNULL,
        env=env, close_fds=True,
    )
    os.close(slave)
    flags = fcntl.fcntl(master, fcntl.F_GETFL)
    fcntl.fcntl(master, fcntl.F_SETFL, flags | os.O_NONBLOCK)

    bytes_drained = 0
    while time.perf_counter() - t0 < timeout:
        try:
            chunk = os.read(master, 65536)
            if chunk:
                bytes_drained += len(chunk)
            else:
                break
        except (BlockingIOError, OSError):
            if proc.poll() is not None:
                break
            time.sleep(0.002)

    rc = proc.poll()
    if rc is None:
        proc.kill()
        rc = -1
    proc.wait()
    os.close(master)
    try:
        os.unlink(wrapper.name)
        os.unlink(env["SMUX_SOCK"])
    except OSError:
        pass
    print(f"    drained {bytes_drained / (1024 * 1024):.1f} MiB host output "
          f"in {time.perf_counter() - t0:.1f}s (rc={rc})")
    return rc


def parse_dat(dat_path: str) -> dict:
    """vtebench --dat: header row of benchmark names, then one row per sample
    (ms), '_' padding shorter sample counts."""
    with open(dat_path) as f:
        lines = [l.split() for l in f if l.strip()]
    if not lines:
        raise RuntimeError(f"empty dat file: {dat_path}")
    names = lines[0]
    samples = {n: [] for n in names}
    for row in lines[1:]:
        for name, val in zip(names, row):
            if val != "_":
                try:
                    samples[name].append(float(val))
                except ValueError:
                    pass
    return samples


def main():
    ap = argparse.ArgumentParser(description="A/B vtebench-through-smux regression harness")
    ap.add_argument("--base", required=True, help="smux binary (control)")
    ap.add_argument("--opt", required=True, help="smux binary (candidate)")
    ap.add_argument("--vtebench", default=DEFAULT_VTEBENCH)
    ap.add_argument("--benchmarks", default=DEFAULT_BENCHDIR)
    ap.add_argument("--runs", type=int, default=3, help="paired runs per binary")
    ap.add_argument("--max-secs", type=int, default=3, help="vtebench per-benchmark budget")
    ap.add_argument("--warmup", type=int, default=1)
    ap.add_argument("--threshold", type=float, default=10.0, help="%% median regression that FAILs")
    ap.add_argument("--timeout", type=float, default=240.0, help="per-run hard timeout (s)")
    args = ap.parse_args()

    ts = datetime.now().strftime("%Y%m%d_%H%M%S")
    os.makedirs(RESULTS_DIR, exist_ok=True)
    labels = {"base": short_label(args.base), "opt": short_label(args.opt)}
    print(f"base: {args.base} ({labels['base']})\nopt:  {args.opt} ({labels['opt']})\n")

    # name -> role -> list of per-sample ms across all runs (median-of-runs done per sample pool)
    pool = {}
    order = []
    for run in range(1, args.runs + 1):
        # Interleave (base, opt) per round to cancel slow drift.
        for role, binary in (("base", args.base), ("opt", args.opt)):
            dat = os.path.join(RESULTS_DIR, f"vtebench_ab_{role}_{ts}_{run}.dat")
            print(f">>> run {run}/{args.runs} [{role}] {labels[role]}")
            rc = run_vtebench_in_smux(
                binary, args.vtebench, args.benchmarks, dat,
                args.max_secs, args.warmup, args.timeout,
            )
            if not os.path.exists(dat):
                print(f"    ERROR: no dat produced (rc={rc})", file=sys.stderr)
                sys.exit(2)
            for name, vals in parse_dat(dat).items():
                if name not in pool:
                    pool[name] = {"base": [], "opt": []}
                    order.append(name)
                pool[name][role].extend(vals)

    print(f"\n{'benchmark':26s} {'base med':>10s} {'opt med':>10s} {'base mean':>10s} "
          f"{'opt mean':>9s} {'delta':>8s} {'base p90':>9s} {'opt p90':>9s}  verdict")
    breaches = []
    csv_rows = []
    for name in order:
        b, o = pool[name]["base"], pool[name]["opt"]
        if not b or not o:
            print(f"{name:26s} insufficient samples")
            continue
        bm, om = statistics.median(b), statistics.median(o)
        # Gate on the MEAN: samples are integer-ms, so at sub-10ms benchmarks a
        # one-bucket median shift (e.g. 7->8) reads as +14% while the mean
        # distribution is unchanged. Median stays displayed for continuity.
        bmean, omean = statistics.mean(b), statistics.mean(o)
        bp = sorted(b)[min(len(b) - 1, int(len(b) * 0.9))]
        op = sorted(o)[min(len(o) - 1, int(len(o) * 0.9))]
        delta = ((omean - bmean) / bmean * 100.0) if bmean else 0.0
        ok = delta <= args.threshold
        if not ok:
            breaches.append((name, delta))
        print(f"{name:26s} {bm:9.2f}ms {om:9.2f}ms {bmean:9.2f}ms {omean:8.2f}ms "
              f"{delta:+7.1f}% {bp:8.1f}ms {op:8.1f}ms  {'PASS' if ok else 'FAIL'}")
        csv_rows.append({
            "timestamp": ts, "benchmark": name,
            "base_label": labels["base"], "opt_label": labels["opt"],
            "base_n": len(b), "opt_n": len(o),
            "base_median_ms": round(bm, 3), "opt_median_ms": round(om, 3),
            "base_mean_ms": round(bmean, 3), "opt_mean_ms": round(omean, 3),
            "delta_pct": round(delta, 2),
            "base_p90_ms": round(bp, 3), "opt_p90_ms": round(op, 3),
            "verdict": "PASS" if ok else "FAIL",
        })

    csv_path = os.path.join(RESULTS_DIR, "vtebench_ab.csv")
    exists = os.path.exists(csv_path)
    with open(csv_path, "a", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(csv_rows[0].keys()))
        if not exists:
            w.writeheader()
        w.writerows(csv_rows)
    print(f"\nSaved: {csv_path}")

    if breaches:
        print(f"REGRESSION >{args.threshold}% on: "
              + ", ".join(f"{n} ({d:+.1f}%)" for n, d in breaches))
        sys.exit(1)
    print(f"No benchmark regressed more than {args.threshold}%.")


if __name__ == "__main__":
    main()

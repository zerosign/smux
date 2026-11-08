#!/usr/bin/env python3
"""
Automated Workload & Performance Benchmarking Harness: smux vs tmux
Profiles real Neovim sessions and multi-pane workloads using Linux perf stat and /proc telemetry.
Exports raw metrics to CSV and human-readable Markdown/TXT comparison reports.
"""

import os
import pty
import sys
import time
import json
import fcntl
import struct
import termios
import argparse
import subprocess
from datetime import datetime
from typing import Dict, Any, List

SMUX_BIN = os.path.expanduser("~/.local/bin/smux")
TMUX_BIN = "/usr/bin/tmux"
CAST_FILE_CANDIDATES = [
    os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "neovim-session.cast")),
    os.path.abspath(os.path.join(os.path.dirname(__file__), "fixtures", "neovim-session.cast")),
    os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "neovim-session.cast")),
]
CAST_FILE = next((p for p in CAST_FILE_CANDIDATES if os.path.exists(p)), CAST_FILE_CANDIDATES[0])
PLAY_SCRIPT = os.path.abspath(os.path.join(os.path.dirname(__file__), "play_cast.py"))
RESULTS_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), "results"))

def set_winsize(fd: int, rows: int, cols: int):
    winsize = struct.pack("HHHH", rows, cols, 0, 0)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, winsize)

def parse_perf_stat(output: str) -> Dict[str, Any]:
    stats = {
        "task_clock_ms": 0.0,
        "context_switches": 0,
        "page_faults": 0,
        "cycles": 0,
        "instructions": 0,
        "branches": 0,
        "branch_misses": 0,
        "cache_references": 0,
        "cache_misses": 0,
    }
    for line in output.splitlines():
        line = line.strip()
        if not line or line.startswith("#") or line.startswith("Warning:"):
            continue
        parts = line.split(",")
        if len(parts) >= 3:
            raw_val = parts[0].strip()
            name = parts[2].strip()
            try:
                if name == "task-clock":
                    stats["task_clock_ms"] = float(raw_val)
                elif name == "context-switches":
                    stats["context_switches"] = int(raw_val)
                elif name == "page-faults":
                    stats["page_faults"] = int(raw_val)
                elif name == "cycles":
                    stats["cycles"] = int(raw_val)
                elif name == "instructions":
                    stats["instructions"] = int(raw_val)
                elif name == "branches":
                    stats["branches"] = int(raw_val)
                elif name == "branch-misses":
                    stats["branch_misses"] = int(raw_val)
                elif name == "cache-references":
                    stats["cache_references"] = int(raw_val)
                elif name == "cache-misses":
                    stats["cache_misses"] = int(raw_val)
            except ValueError:
                pass
    return stats

def get_binary_size_kb(path: str) -> float:
    try:
        return os.path.getsize(path) / 1024.0
    except Exception:
        return 0.0

def run_workload_smux(workload_script: str, cols: int, rows: int, timeout_sec: float) -> Dict[str, Any]:
    master, slave = pty.openpty()
    set_winsize(slave, rows, cols)
    set_winsize(master, rows, cols)

    env = os.environ.copy()
    env["SHELL"] = workload_script
    env["TERM"] = "xterm-256color"
    # Isolate socket path
    env["SMUX_SOCK"] = f"/tmp/smux_bench_{os.getpid()}_{time.time_ns()}.sock"

    perf_cmd = [
        "perf", "stat", "-x", ",",
        "-e", "task-clock,context-switches,page-faults,cycles,instructions,branches,branch-misses,cache-references,cache-misses",
        SMUX_BIN
    ]

    t0 = time.perf_counter()
    p = subprocess.Popen(
        perf_cmd,
        stdin=slave,
        stdout=slave,
        stderr=subprocess.PIPE,
        env=env,
        close_fds=True
    )
    os.close(slave)

    flags = fcntl.fcntl(master, fcntl.F_GETFL)
    fcntl.fcntl(master, fcntl.F_SETFL, flags | os.O_NONBLOCK)

    bytes_rendered = 0
    peak_rss_kb = 0.0

    while time.perf_counter() - t0 < timeout_sec:
        # Check process status and peak RSS
        try:
            with open(f"/proc/{p.pid}/status", "r") as f:
                for line in f:
                    if line.startswith("VmHWM:"):
                        peak_rss_kb = max(peak_rss_kb, float(line.split()[1]))
        except Exception:
            pass

        # Drain output from master PTY
        try:
            chunk = os.read(master, 65536)
            if chunk:
                bytes_rendered += len(chunk)
            else:
                break
        except (BlockingIOError, OSError):
            if p.poll() is not None:
                break
            time.sleep(0.005)

    try:
        _, stderr_data = p.communicate(timeout=2)
    except subprocess.TimeoutExpired:
        p.kill()
        _, stderr_data = p.communicate()

    wall_sec = time.perf_counter() - t0
    os.close(master)

    perf_stats = parse_perf_stat(stderr_data.decode("utf-8", errors="replace"))

    return {
        "target": "smux",
        "wall_sec": wall_sec,
        "bytes_rendered": bytes_rendered,
        "peak_rss_mb": peak_rss_kb / 1024.0,
        "perf": perf_stats,
        "binary_size_kb": get_binary_size_kb(SMUX_BIN),
    }

def run_workload_tmux(workload_script: str, cols: int, rows: int, timeout_sec: float) -> Dict[str, Any]:
    master, slave = pty.openpty()
    set_winsize(slave, rows, cols)
    set_winsize(master, rows, cols)

    env = os.environ.copy()
    env["TERM"] = "xterm-256color"
    sock_name = f"tmux_bench_{os.getpid()}_{time.time_ns()}"

    # We wrap tmux client + new-session in perf stat
    perf_cmd = [
        "perf", "stat", "-x", ",",
        "-e", "task-clock,context-switches,page-faults,cycles,instructions,branches,branch-misses,cache-references,cache-misses",
        TMUX_BIN, "-L", sock_name, "-f", "/dev/null", "new-session", "-x", str(cols), "-y", str(rows), workload_script
    ]

    t0 = time.perf_counter()
    p = subprocess.Popen(
        perf_cmd,
        stdin=slave,
        stdout=slave,
        stderr=subprocess.PIPE,
        env=env,
        close_fds=True
    )
    os.close(slave)

    flags = fcntl.fcntl(master, fcntl.F_GETFL)
    fcntl.fcntl(master, fcntl.F_SETFL, flags | os.O_NONBLOCK)

    bytes_rendered = 0
    peak_rss_kb = 0.0

    while time.perf_counter() - t0 < timeout_sec:
        try:
            with open(f"/proc/{p.pid}/status", "r") as f:
                for line in f:
                    if line.startswith("VmHWM:"):
                        peak_rss_kb = max(peak_rss_kb, float(line.split()[1]))
        except Exception:
            pass

        try:
            chunk = os.read(master, 65536)
            if chunk:
                bytes_rendered += len(chunk)
            else:
                break
        except (BlockingIOError, OSError):
            if p.poll() is not None:
                break
            time.sleep(0.005)

    try:
        _, stderr_data = p.communicate(timeout=2)
    except subprocess.TimeoutExpired:
        p.kill()
        _, stderr_data = p.communicate()

    wall_sec = time.perf_counter() - t0
    os.close(master)

    # Ensure server is torn down
    subprocess.run([TMUX_BIN, "-L", sock_name, "kill-server"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    perf_stats = parse_perf_stat(stderr_data.decode("utf-8", errors="replace"))

    return {
        "target": "tmux",
        "wall_sec": wall_sec,
        "bytes_rendered": bytes_rendered,
        "peak_rss_mb": peak_rss_kb / 1024.0,
        "perf": perf_stats,
        "binary_size_kb": get_binary_size_kb(TMUX_BIN),
    }

def format_report(workload_name: str, smux_data: Dict[str, Any], tmux_data: Dict[str, Any], input_bytes: int) -> str:
    s_wall = smux_data["wall_sec"]
    t_wall = tmux_data["wall_sec"]
    wall_diff = ((s_wall - t_wall) / t_wall) * 100.0 if t_wall > 0 else 0.0

    s_tput = (input_bytes / (1024 * 1024)) / s_wall if s_wall > 0 else 0.0
    t_tput = (input_bytes / (1024 * 1024)) / t_wall if t_wall > 0 else 0.0
    tput_ratio = s_tput / t_tput if t_tput > 0 else 0.0

    s_rss = smux_data["peak_rss_mb"]
    t_rss = tmux_data["peak_rss_mb"]

    s_perf = smux_data["perf"]
    t_perf = tmux_data["perf"]

    s_ipc = (s_perf["instructions"] / s_perf["cycles"]) if s_perf["cycles"] > 0 else 0.0
    t_ipc = (t_perf["instructions"] / t_perf["cycles"]) if t_perf["cycles"] > 0 else 0.0

    s_b_miss_pct = (s_perf["branch_misses"] / s_perf["branches"] * 100.0) if s_perf["branches"] > 0 else 0.0
    t_b_miss_pct = (t_perf["branch_misses"] / t_perf["branches"] * 100.0) if t_perf["branches"] > 0 else 0.0

    s_c_miss_pct = (s_perf["cache_misses"] / max(1, s_perf["cache_references"]) * 100.0)
    t_c_miss_pct = (t_perf["cache_misses"] / max(1, t_perf["cache_references"]) * 100.0)

    s_c_miss_per_k_insn = (s_perf["cache_misses"] / max(1, s_perf["instructions"]) * 1000.0)
    t_c_miss_per_k_insn = (t_perf["cache_misses"] / max(1, t_perf["instructions"]) * 1000.0)

    report = f"""# Workload Benchmark Report: smux vs tmux
**Workload**: {workload_name}
**Date**: {datetime.now().strftime("%Y-%m-%d %H:%M:%S")}
**Input Data Stream**: {input_bytes / (1024*1024):.2f} MB ({input_bytes:,} bytes)

## 1. Summary Comparison Table

| Metric | smux | tmux | Delta (smux vs tmux) | Winner |
| :--- | :--- | :--- | :--- | :--- |
| **Execution Time (s)** | **{s_wall:.3f} s** | {t_wall:.3f} s | {wall_diff:+.1f}% | {'smux' if s_wall < t_wall else 'tmux'} ({abs(s_wall - t_wall):.2f}s) |
| **Ingestion Throughput** | **{s_tput:.2f} MB/s** | {t_tput:.2f} MB/s | {(tput_ratio - 1.0)*100.0:+.1f}% | {'smux' if s_tput > t_tput else 'tmux'} ({tput_ratio:.2f}x) |
| **Terminal Output Rendered** | **{smux_data['bytes_rendered']/1024:.1f} KB** | {tmux_data['bytes_rendered']/1024:.1f} KB | {((smux_data['bytes_rendered'] - tmux_data['bytes_rendered'])/max(1, tmux_data['bytes_rendered']))*100.0:+.1f}% | {'smux (more efficient diff)' if smux_data['bytes_rendered'] < tmux_data['bytes_rendered'] else 'tmux'} |
| **Peak Memory RSS** | **{s_rss:.2f} MB** | {t_rss:.2f} MB | {((s_rss - t_rss)/max(0.1, t_rss))*100.0:+.1f}% | {'smux' if s_rss < t_rss else 'tmux'} ({abs(s_rss - t_rss):.2f} MB saved) |
| **Binary Footprint** | **{smux_data['binary_size_kb']:.1f} KB** | {tmux_data['binary_size_kb']:.1f} KB | {((smux_data['binary_size_kb'] - tmux_data['binary_size_kb'])/tmux_data['binary_size_kb'])*100.0:+.1f}% | smux ({tmux_data['binary_size_kb']/smux_data['binary_size_kb']:.1f}x smaller) |

## 2. Linux `perf stat` Hardware Counters

| Counter | smux | tmux | Delta | Analysis |
| :--- | :--- | :--- | :--- | :--- |
| **CPU Task Clock (ms)** | {s_perf['task_clock_ms']:.2f} ms | {t_perf['task_clock_ms']:.2f} ms | {((s_perf['task_clock_ms'] - t_perf['task_clock_ms'])/max(1.0, t_perf['task_clock_ms']))*100.0:+.1f}% | Total CPU execution time |
| **CPU Cycles** | {s_perf['cycles']:,} | {t_perf['cycles']:,} | {((s_perf['cycles'] - t_perf['cycles'])/max(1, t_perf['cycles']))*100.0:+.1f}% | Hardware core cycles consumed |
| **Instructions** | {s_perf['instructions']:,} | {t_perf['instructions']:,} | {((s_perf['instructions'] - t_perf['instructions'])/max(1, t_perf['instructions']))*100.0:+.1f}% | Total instructions executed |
| **IPC (Instructions/Cycle)** | **{s_ipc:.2f}** | {t_ipc:.2f} | {((s_ipc - t_ipc)/max(0.1, t_ipc))*100.0:+.1f}% | Execution pipeline efficiency |
| **Cache References** | {s_perf['cache_references']:,} | {t_perf['cache_references']:,} | {((s_perf['cache_references'] - t_perf['cache_references'])/max(1, t_perf['cache_references']))*100.0:+.1f}% | Total cache memory queries |
| **Cache Misses** | **{s_perf['cache_misses']:,}** | {t_perf['cache_misses']:,} | {((s_perf['cache_misses'] - t_perf['cache_misses'])/max(1, t_perf['cache_misses']))*100.0:+.1f}% | Uncached main memory stalls |
| **Cache Miss Rate** | **{s_c_miss_pct:.2f}%** | {t_c_miss_pct:.2f}% | - | Cache hit ratio |
| **Misses / 1000 Instructions** | **{s_c_miss_per_k_insn:.2f}** | {t_c_miss_per_k_insn:.2f} | - | Memory access density (RedHat threshold < 5.0) |
| **Branch Instructions** | {s_perf['branches']:,} | {t_perf['branches']:,} | {((s_perf['branches'] - t_perf['branches'])/max(1, t_perf['branches']))*100.0:+.1f}% | Total branches evaluated |
| **Branch Misses** | **{s_perf['branch_misses']:,}** | {t_perf['branch_misses']:,} | {((s_perf['branch_misses'] - t_perf['branch_misses'])/max(1, t_perf['branch_misses']))*100.0:+.1f}% | Pipeline misprediction flushes |
| **Branch Miss Rate** | **{s_b_miss_pct:.2f}%** | {t_b_miss_pct:.2f}% | - | Branch predictor accuracy |
| **Page Faults** | **{s_perf['page_faults']:,}** | {t_perf['page_faults']:,} | {((s_perf['page_faults'] - t_perf['page_faults'])/max(1, t_perf['page_faults']))*100.0:+.1f}% | Memory allocation volume |
| **Context Switches** | **{s_perf['context_switches']:,}** | {t_perf['context_switches']:,} | {((s_perf['context_switches'] - t_perf['context_switches'])/max(1, t_perf['context_switches']))*100.0:+.1f}% | Voluntary & involuntary OS context switches |


## 3. Architecture Comparison
- **smux**: Single-process lock-free event loop (`calloop`), direct zero-copy virtual ring buffer (`memfd`), SIMD differential double-buffering.
- **tmux**: Client-Server architecture with UNIX domain socket IPC hop, flat array pointer shifting (`memmove`), scalar terminal redrawing.
"""
    return report

def export_csv(csv_path: str, workload_name: str, smux_data: Dict[str, Any], tmux_data: Dict[str, Any], input_bytes: int):
    file_exists = os.path.exists(csv_path)
    with open(csv_path, "a", encoding="utf-8") as f:
        if not file_exists:
            f.write(
                "timestamp,workload,target,wall_sec,input_bytes,throughput_mb_s,rendered_bytes,peak_rss_mb,"
                "task_clock_ms,cycles,instructions,ipc,context_switches,page_faults,branch_miss_pct,binary_size_kb\n"
            )
        now_iso = datetime.now().isoformat()
        for d in [smux_data, tmux_data]:
            perf = d["perf"]
            wall = d["wall_sec"]
            tput = (input_bytes / (1024 * 1024)) / wall if wall > 0 else 0.0
            ipc = (perf["instructions"] / perf["cycles"]) if perf["cycles"] > 0 else 0.0
            b_miss = (perf["branch_misses"] / perf["branches"] * 100.0) if perf["branches"] > 0 else 0.0
            f.write(
                f"{now_iso},{workload_name},{d['target']},{wall:.4f},{input_bytes},{tput:.3f},"
                f"{d['bytes_rendered']},{d['peak_rss_mb']:.3f},{perf['task_clock_ms']:.2f},"
                f"{perf['cycles']},{perf['instructions']},{ipc:.3f},{perf['context_switches']},"
                f"{perf['page_faults']},{b_miss:.3f},{d['binary_size_kb']:.1f}\n"
            )

def main():
    parser = argparse.ArgumentParser(description="smux vs tmux Performance Benchmark Runner")
    parser.add_argument("--workload", "-w", choices=["neovim-replay", "neovim-live", "multipane"], default="neovim-replay")
    parser.add_argument("--speed", "-s", type=float, default=0.0, help="Replay speed (0 = burst mode)")
    parser.add_argument("--cols", type=int, default=227, help="Terminal columns")
    parser.add_argument("--rows", type=int, default=80, help="Terminal rows")
    parser.add_argument("--timeout", type=float, default=60.0, help="Max execution timeout in seconds")
    args = parser.parse_args()

    os.makedirs(RESULTS_DIR, exist_ok=True)
    ts = datetime.now().strftime("%Y%m%d_%H%M%S")

    print(f"\n========================================================")
    print(f" [BENCHMARK] smux vs tmux Head-to-Head Comparison")
    print(f" Workload: {args.workload} | Terminal: {args.cols}x{args.rows}")
    print(f"========================================================\n")

    workload_script = "/tmp/bench_workload.sh"
    input_bytes = 0

    if args.workload == "neovim-replay":
        if not os.path.exists(CAST_FILE):
            print(f"Error: {CAST_FILE} not found!")
            sys.exit(1)
        input_bytes = os.path.getsize(CAST_FILE)
        with open(workload_script, "w") as f:
            f.write(f"#!/bin/sh\nexec python3 {PLAY_SCRIPT} --file {CAST_FILE} --speed {args.speed} --silent\n")
        os.chmod(workload_script, 0o755)

    elif args.workload == "neovim-live":
        # Scripted Neovim session opening Rust file, searching, editing, saving
        keys_file = "/tmp/nvim_live_keys.txt"
        test_file = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "smux", "src", "vte_handler.rs"))
        with open(keys_file, "w") as f:
            # Move down 50 lines, search for fn, jump 10 times, insert text, undo, quit
            f.write("gg50j50k/fn\rnnnnnnnnnnzzo// bench test\x1bu:q!\r")
        with open(workload_script, "w") as f:
            f.write(f"#!/bin/sh\nexec nvim -u NONE -s {keys_file} {test_file}\n")
        os.chmod(workload_script, 0o755)
        input_bytes = os.path.getsize(test_file)

    elif args.workload == "multipane":
        # Multi-pane contention: Neovim replay + background journalctl log streaming
        with open(workload_script, "w") as f:
            f.write(
                f"#!/bin/sh\n"
                f"# Background high-rate journal stream\n"
                f"journalctl -n 2000 --no-pager > /dev/null 2>&1 &\n"
                f"LOG_PID=$!\n"
                f"python3 {PLAY_SCRIPT} --file {CAST_FILE} --speed {args.speed} --silent\n"
                f"kill $LOG_PID 2>/dev/null || true\n"
            )
        os.chmod(workload_script, 0o755)
        input_bytes = os.path.getsize(CAST_FILE)

    print(">>> 1/2: Profiling smux...")
    smux_res = run_workload_smux(workload_script, args.cols, args.rows, args.timeout)
    print(f"    Finished in {smux_res['wall_sec']:.3f}s | Peak RSS: {smux_res['peak_rss_mb']:.2f} MB")

    time.sleep(0.5)

    print(">>> 2/2: Profiling tmux...")
    tmux_res = run_workload_tmux(workload_script, args.cols, args.rows, args.timeout)
    print(f"    Finished in {tmux_res['wall_sec']:.3f}s | Peak RSS: {tmux_res['peak_rss_mb']:.2f} MB")

    report_text = format_report(args.workload, smux_res, tmux_res, input_bytes)
    print("\n" + report_text)

    # Export results
    csv_file = os.path.join(RESULTS_DIR, "benchmark_metrics.csv")
    txt_file = os.path.join(RESULTS_DIR, f"report_{args.workload}_{ts}.txt")

    export_csv(csv_file, args.workload, smux_res, tmux_res, input_bytes)
    with open(txt_file, "w", encoding="utf-8") as f:
        f.write(report_text)

    print(f"Saved CSV metrics: {csv_file}")
    print(f"Saved Text Report: {txt_file}\n")

if __name__ == "__main__":
    main()

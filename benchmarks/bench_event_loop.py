#!/usr/bin/env python3
"""
Head-to-head E2E benchmark for smux event-loop, PTY drain, and tab-bar optimizations:
1. idle_wakeups: 1.5s completely idle session (measures context-switches & task-clock).
2. flood_ctrl_c: Sustained flood interrupted by Ctrl+C on stdin (measures preemption latency).
3. static_tab_tui: 2,000 single-row TUI updates with unchanged tab bar (measures pty_read_buf & tab_bar_dirty).
"""

import argparse
import fcntl
import os
import pty
import select
import statistics
import struct
import subprocess
import termios
import time

EVENTS = "task-clock,context-switches,page-faults,cycles,instructions,branches,branch-misses"


def set_winsize(fd: int, rows: int, cols: int):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


def parse_perf(stderr_text: str):
    out = {}
    for line in stderr_text.splitlines():
        parts = line.strip().split(",")
        if len(parts) >= 3:
            val_s, name = parts[0].strip(), parts[2].strip().split(":")[0]
            try:
                out[name] = float(val_s) if name == "task-clock" else int(val_s)
            except ValueError:
                pass
    return out


def run_pty_perf(binary: str, shell_cmd: str, send_ctrl_c_after: float = 0.0, timeout: float = 15.0):
    master, slave = pty.openpty()
    set_winsize(slave, 40, 120)
    set_winsize(master, 40, 120)

    env = os.environ.copy()
    env["SHELL"] = shell_cmd
    env["TERM"] = "xterm-256color"
    env["SMUX_SOCK"] = f"/tmp/smux_evbench_{os.getpid()}_{time.time_ns()}.sock"

    cmd = ["perf", "stat", "-x", ",", "-e", EVENTS, binary]
    t0 = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        stdin=slave,
        stdout=slave,
        stderr=subprocess.PIPE,
        env=env,
        close_fds=True,
    )
    os.close(slave)

    ctrl_c_sent = False
    t_ctrl_c = 0.0
    bytes_out = 0

    while True:
        now = time.perf_counter()
        if now - t0 > timeout:
            proc.kill()
            break

        if send_ctrl_c_after > 0.0 and not ctrl_c_sent and (now - t0) >= send_ctrl_c_after:
            os.write(master, b"\x03")
            t_ctrl_c = time.perf_counter()
            ctrl_c_sent = True

        r, _, _ = select.select([master], [], [], 0.02)
        if master in r:
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                bytes_out += len(data)
            except OSError:
                break

        if proc.poll() is not None:
            while True:
                r2, _, _ = select.select([master], [], [], 0.01)
                if master not in r2:
                    break
                try:
                    data = os.read(master, 65536)
                    if not data:
                        break
                    bytes_out += len(data)
                except OSError:
                    break
            break

    wall = time.perf_counter() - t0
    ctrl_c_react = (time.perf_counter() - t_ctrl_c) if ctrl_c_sent else 0.0
    os.close(master)
    _, stderr = proc.communicate()
    if os.path.exists(env["SMUX_SOCK"]):
        try:
            os.remove(env["SMUX_SOCK"])
        except OSError:
            pass
    return {
        "wall_sec": wall,
        "ctrl_c_sec": ctrl_c_react,
        "bytes": bytes_out,
        "perf": parse_perf(stderr.decode("utf-8", errors="replace")),
    }


def measure_typing_latency(binary: str, samples: int = 200):
    echo_py = "/tmp/bench_ev_echo.py"
    with open(echo_py, "w") as f:
        f.write(
            "#!/usr/bin/env python3\n"
            "import os, tty\n"
            "tty.setraw(0)\n"
            "os.write(1, b'READY')\n"
            "while True:\n"
            "    b = os.read(0, 64)\n"
            "    if not b or b'\\x04' in b:\n"
            "        break\n"
            "    os.write(1, b)\n"
        )
    os.chmod(echo_py, 0o755)

    master, slave = pty.openpty()
    set_winsize(slave, 40, 120)
    set_winsize(master, 40, 120)

    env = os.environ.copy()
    env["SHELL"] = echo_py
    env["TERM"] = "xterm-256color"
    env["SMUX_SOCK"] = f"/tmp/smux_type_{os.getpid()}_{time.time_ns()}.sock"

    proc = subprocess.Popen(
        [binary],
        stdin=slave,
        stdout=slave,
        stderr=subprocess.DEVNULL,
        env=env,
        close_fds=True,
    )
    os.close(slave)

    buf = b""
    deadline = time.perf_counter() + 5.0
    while b"READY" not in buf and time.perf_counter() < deadline:
        r, _, _ = select.select([master], [], [], 0.05)
        if master in r:
            buf += os.read(master, 65536)

    while True:
        r, _, _ = select.select([master], [], [], 0.05)
        if master not in r:
            break
        os.read(master, 65536)

    latencies_us = []
    for i in range(samples + 10):
        ch = bytes([ord("a") + (i % 26)])
        t0 = time.perf_counter_ns()
        os.write(master, ch)
        end_t = time.perf_counter() + 1.0
        while time.perf_counter() < end_t:
            r, _, _ = select.select([master], [], [], 0.05)
            if master in r:
                data = os.read(master, 65536)
                if ch in data:
                    t1 = time.perf_counter_ns()
                    if i >= 10:
                        latencies_us.append((t1 - t0) / 1000.0)
                    break
        time.sleep(0.002)

    os.write(master, b"\x04")
    proc.wait(timeout=3)
    os.close(master)
    for p in (echo_py, env["SMUX_SOCK"]):
        if os.path.exists(p):
            try:
                os.remove(p)
            except OSError:
                pass

    latencies_us.sort()
    n = max(1, len(latencies_us))
    return {
        "min": latencies_us[0] if latencies_us else 0.0,
        "p50": statistics.median(latencies_us) if latencies_us else 0.0,
        "p90": latencies_us[min(n - 1, int(n * 0.90))] if latencies_us else 0.0,
        "p99": latencies_us[min(n - 1, int(n * 0.99))] if latencies_us else 0.0,
        "max": latencies_us[-1] if latencies_us else 0.0,
    }


def measure_neovim_lsp(binary: str, target_file: str):
    nvim_sh = "/tmp/bench_ev_nvim.sh"
    with open(nvim_sh, "w") as f:
        f.write(f"#!/bin/sh\nexec nvim {target_file}\n")
    os.chmod(nvim_sh, 0o755)

    master, slave = pty.openpty()
    set_winsize(slave, 40, 120)
    set_winsize(master, 40, 120)

    env = os.environ.copy()
    env["SHELL"] = nvim_sh
    env["TERM"] = "xterm-256color"
    env["SMUX_SOCK"] = f"/tmp/smux_nvim_{os.getpid()}_{time.time_ns()}.sock"

    cmd = ["perf", "stat", "-x", ",", "-e", EVENTS, binary]
    proc = subprocess.Popen(
        cmd,
        stdin=slave,
        stdout=slave,
        stderr=subprocess.PIPE,
        env=env,
        close_fds=True,
    )
    os.close(slave)

    bytes_out = 0
    # Let nvim + user config + rust-analyzer initialize (~2.5s), draining output
    init_deadline = time.perf_counter() + 2.5
    while time.perf_counter() < init_deadline:
        r, _, _ = select.select([master], [], [], 0.05)
        if master in r:
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                bytes_out += len(data)
            except OSError:
                break

    latencies_us = []
    # 1. Normal mode j/k navigation + 2. Insert mode typing triggering LSP/Treesitter
    seq = [b"j"] * 20 + [b"k"] * 20 + [b"o"] + [bytes([c]) for c in b"let _x = self;"]
    for key in seq:
        t0 = time.perf_counter_ns()
        os.write(master, key)
        end_t = time.perf_counter() + 0.5
        while time.perf_counter() < end_t:
            r, _, _ = select.select([master], [], [], 0.05)
            if master in r:
                data = os.read(master, 65536)
                bytes_out += len(data)
                if data:
                    t1 = time.perf_counter_ns()
                    latencies_us.append((t1 - t0) / 1000.0)
                    break
        time.sleep(0.015)
        # Drain any trailing LSP popup / async redraw bytes
        while True:
            r, _, _ = select.select([master], [], [], 0.005)
            if master not in r:
                break
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                bytes_out += len(data)
            except OSError:
                break

    # Exit nvim cleanly without saving
    os.write(master, b"\x1b:qa!\r")
    drain_end = time.perf_counter() + 3.0
    while proc.poll() is None and time.perf_counter() < drain_end:
        r, _, _ = select.select([master], [], [], 0.05)
        if master in r:
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                bytes_out += len(data)
            except OSError:
                break
    if proc.poll() is None:
        proc.kill()

    os.close(master)
    _, stderr = proc.communicate()
    for p in (nvim_sh, env["SMUX_SOCK"]):
        if os.path.exists(p):
            try:
                os.remove(p)
            except OSError:
                pass

    latencies_us.sort()
    n = max(1, len(latencies_us))
    return {
        "p50": statistics.median(latencies_us) if latencies_us else 0.0,
        "p90": latencies_us[min(n - 1, int(n * 0.90))] if latencies_us else 0.0,
        "p99": latencies_us[min(n - 1, int(n * 0.99))] if latencies_us else 0.0,
        "bytes": bytes_out,
        "perf": parse_perf(stderr.decode("utf-8", errors="replace")),
    }


def make_scripts():
    s_idle = "/tmp/bench_ev_idle.sh"
    with open(s_idle, "w") as f:
        f.write("#!/bin/sh\nsleep 1.5\n")
    os.chmod(s_idle, 0o755)

    s_flood = "/tmp/bench_ev_flood.sh"
    with open(s_flood, "w") as f:
        f.write("#!/bin/sh\nexec yes \"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\"\n")
    os.chmod(s_flood, 0o755)

    s_tui = "/tmp/bench_ev_tui.sh"
    with open(s_tui, "w") as f:
        f.write(
            "#!/bin/sh\n"
            "python3 -c '"
            "import sys; w = sys.stdout.buffer.write; f = sys.stdout.buffer.flush; "
            "[w(f\"\\x1b[2;1Hframe {i:05d} status=running\".encode()) or f() for i in range(2000)]"
            "'\n"
        )
    os.chmod(s_tui, 0o755)
    return s_idle, s_flood, s_tui


def report_case(title, r_base, r_opt, extra_metric=None):
    def med(rs, key, sub=None):
        vals = [r[key][sub] if sub else r[key] for r in rs]
        return statistics.median(vals)

    print(f"\n=== {title} (median of {len(r_base)} runs) ===")
    rows = [
        ("wall_sec", None, ".4f"),
        ("task-clock", "perf", ".2f"),
        ("context-switches", "perf", ",.0f"),
        ("cycles", "perf", ",.0f"),
        ("instructions", "perf", ",.0f"),
        ("branches", "perf", ",.0f"),
        ("page-faults", "perf", ",.0f"),
    ]
    if extra_metric:
        rows.insert(1, extra_metric)

    for label, kind, fmt in rows:
        v1 = med(r_base, kind, label) if kind == "perf" else med(r_base, label)
        v2 = med(r_opt, kind, label) if kind == "perf" else med(r_opt, label)
        delta = ((v2 - v1) / v1 * 100.0) if v1 else 0.0
        print(f"  {label:18s} | base={format(v1, fmt):>14s} | opt={format(v2, fmt):>14s} | delta={delta:+6.2f}%")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True)
    ap.add_argument("--opt", required=True)
    ap.add_argument("--runs", type=int, default=3)
    args = ap.parse_args()

    s_idle, s_flood, s_tui = make_scripts()

    # Warmup
    run_pty_perf(args.base, s_tui)
    run_pty_perf(args.opt, s_tui)

    b_idle = [run_pty_perf(args.base, s_idle) for _ in range(args.runs)]
    o_idle = [run_pty_perf(args.opt, s_idle) for _ in range(args.runs)]
    report_case("idle_wakeups (1.5s idle)", b_idle, o_idle)

    b_flood = [run_pty_perf(args.base, s_flood, send_ctrl_c_after=0.25) for _ in range(args.runs)]
    o_flood = [run_pty_perf(args.opt, s_flood, send_ctrl_c_after=0.25) for _ in range(args.runs)]
    report_case("flood_ctrl_c (yes + Ctrl+C)", b_flood, o_flood, ("ctrl_c_sec", None, ".4f"))

    b_tui = [run_pty_perf(args.base, s_tui) for _ in range(args.runs)]
    o_tui = [run_pty_perf(args.opt, s_tui) for _ in range(args.runs)]
    report_case("static_tab_tui (2000 single-row updates)", b_tui, o_tui)

    tb = measure_typing_latency(args.base, 200)
    to = measure_typing_latency(args.opt, 200)
    print("\n=== typing_latency (200 raw keystrokes, us) ===")
    for k in ("min", "p50", "p90", "p99", "max"):
        delta = ((to[k] - tb[k]) / tb[k] * 100.0) if tb[k] else 0.0
        print(f"  {k:18s} | base={tb[k]:11.1f} us | opt={to[k]:11.1f} us | delta={delta:+6.2f}%")

    target_rs = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "src", "term", "cursor.rs"))
    nb = measure_neovim_lsp(args.base, target_rs)
    no = measure_neovim_lsp(args.opt, target_rs)
    print("\n=== neovim_lsp_interactive (user nvim config + LSP) ===")
    for k in ("p50", "p90", "p99"):
        delta = ((no[k] - nb[k]) / nb[k] * 100.0) if nb[k] else 0.0
        print(f"  key_{k:14s} | base={nb[k]:11.1f} us | opt={no[k]:11.1f} us | delta={delta:+6.2f}%")
    for k in ("task-clock", "cycles", "instructions", "branches"):
        v1 = nb["perf"].get(k, 0)
        v2 = no["perf"].get(k, 0)
        delta = ((v2 - v1) / v1 * 100.0) if v1 else 0.0
        fmt = ".2f" if k == "task-clock" else ",.0f"
        print(f"  {k:18s} | base={format(v1, fmt):>14s} | opt={format(v2, fmt):>14s} | delta={delta:+6.2f}%")

    for p in (s_idle, s_flood, s_tui):
        try:
            os.remove(p)
        except OSError:
            pass


if __name__ == "__main__":
    main()

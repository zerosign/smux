#!/usr/bin/env python3
"""
3-Way Head-to-Head Benchmark: smux vs tmux vs zellij
Measures binary size, idle CPU wakeups, bulk ASCII/ANSI ingestion,
raw typing latency, and interactive Neovim + LSP performance.
"""

import argparse
import fcntl
import os
import pty
import select
import shutil
import statistics
import struct
import subprocess
import tempfile
import termios
import time

SMUX_BIN = shutil.which("smux") or "/usr/bin/smux"
TMUX_BIN = "/usr/bin/tmux"
ZELLIJ_BIN = "/usr/bin/zellij"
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


def spawn_mux(mux: str, shell_cmd: str, tmpdir: str, use_perf: bool = True):
    env = os.environ.copy()
    env["SHELL"] = shell_cmd
    env["TERM"] = "xterm-256color"
    uid = f"{os.getpid()}_{time.time_ns()}"

    if mux == "smux":
        env["SMUX_SOCK"] = os.path.join(tmpdir, f"smux_{uid}.sock")
        cmd = [SMUX_BIN]
        cleanup = lambda: None
    elif mux == "tmux":
        env["TMUX_TMPDIR"] = tmpdir
        sock = f"tmux_{uid}"
        tmux_conf = os.path.join(tmpdir, "tmux.conf")
        with open(tmux_conf, "w") as f:
            f.write("set -g mouse on\nset -g history-limit 50000\n")
        cmd = [TMUX_BIN, "-L", sock, "-f", tmux_conf, "new-session", shell_cmd]
        cleanup = lambda: subprocess.run(
            [TMUX_BIN, "-L", sock, "kill-server"],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
    elif mux == "zellij":
        cfg_path = os.path.join(tmpdir, f"zellij_{uid}.kdl")
        with open(cfg_path, "w") as f:
            f.write(
                f'default_shell "{shell_cmd}"\n'
                "show_startup_tips false\n"
                "show_release_notes false\n"
                "pane_frames false\n"
            )
        sess = f"zj_{uid}"
        env["ZELLIJ_CONFIG_FILE"] = cfg_path
        cmd = [ZELLIJ_BIN, "--config", cfg_path, "-s", sess]
        cleanup = lambda: subprocess.run(
            [ZELLIJ_BIN, "delete-session", sess, "--force"],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
    else:
        raise ValueError(mux)

    if use_perf:
        cmd = ["perf", "stat", "-x", ",", "-e", EVENTS] + cmd
    return cmd, env, cleanup


def run_workload(mux: str, shell_cmd: str, timeout: float = 20.0):
    tmpdir = tempfile.mkdtemp(prefix=f"bench3_{mux}_")
    master, slave = pty.openpty()
    set_winsize(slave, 40, 120)
    set_winsize(master, 40, 120)

    cmd, env, cleanup = spawn_mux(mux, shell_cmd, tmpdir, use_perf=True)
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

    bytes_out = 0
    while True:
        if time.perf_counter() - t0 > timeout:
            proc.kill()
            break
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
    os.close(master)
    _, stderr = proc.communicate()
    cleanup()
    shutil.rmtree(tmpdir, ignore_errors=True)
    return {"wall": wall, "bytes": bytes_out, "perf": parse_perf(stderr.decode("utf-8", errors="replace"))}


def measure_typing(mux: str, samples: int = 100):
    tmpdir = tempfile.mkdtemp(prefix=f"bench3_type_{mux}_")
    echo_py = os.path.join(tmpdir, "echo.py")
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

    cmd, env, cleanup = spawn_mux(mux, echo_py, tmpdir, use_perf=False)
    proc = subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=subprocess.DEVNULL, env=env, close_fds=True)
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

    lats = []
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
                        lats.append((t1 - t0) / 1000.0)
                    break
        time.sleep(0.002)

    os.write(master, b"\x04")
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
    os.close(master)
    cleanup()
    shutil.rmtree(tmpdir, ignore_errors=True)
    lats.sort()
    n = max(1, len(lats))
    return {
        "min": lats[0] if lats else 0.0,
        "p50": statistics.median(lats) if lats else 0.0,
        "p90": lats[min(n - 1, int(n * 0.90))] if lats else 0.0,
        "p99": lats[min(n - 1, int(n * 0.99))] if lats else 0.0,
    }


def measure_nvim(mux: str, target_rs: str):
    tmpdir = tempfile.mkdtemp(prefix=f"bench3_nvim_{mux}_")
    nvim_sh = os.path.join(tmpdir, "run_nvim.sh")
    with open(nvim_sh, "w") as f:
        f.write(f"#!/bin/sh\nexec nvim {target_rs}\n")
    os.chmod(nvim_sh, 0o755)

    master, slave = pty.openpty()
    set_winsize(slave, 40, 120)
    set_winsize(master, 40, 120)

    cmd, env, cleanup = spawn_mux(mux, nvim_sh, tmpdir, use_perf=True)
    proc = subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=subprocess.PIPE, env=env, close_fds=True)
    os.close(slave)

    bytes_out = 0
    init_end = time.perf_counter() + 2.5
    while time.perf_counter() < init_end:
        r, _, _ = select.select([master], [], [], 0.05)
        if master in r:
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                bytes_out += len(data)
            except OSError:
                break

    lats = []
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
                    lats.append((time.perf_counter_ns() - t0) / 1000.0)
                    break
        time.sleep(0.015)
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
    cleanup()
    shutil.rmtree(tmpdir, ignore_errors=True)
    lats.sort()
    n = max(1, len(lats))
    return {
        "p50": statistics.median(lats) if lats else 0.0,
        "p90": lats[min(n - 1, int(n * 0.90))] if lats else 0.0,
        "bytes": bytes_out,
        "perf": parse_perf(stderr.decode("utf-8", errors="replace")),
    }


def measure_nvim_scroll(mux: str, target_rs: str):
    tmpdir = tempfile.mkdtemp(prefix=f"bench3_nscroll_{mux}_")
    nvim_sh = os.path.join(tmpdir, "run_nvim.sh")
    with open(nvim_sh, "w") as f:
        f.write(f"#!/bin/sh\nexec nvim -u NONE {target_rs}\n")
    os.chmod(nvim_sh, 0o755)

    master, slave = pty.openpty()
    set_winsize(slave, 40, 120)
    set_winsize(master, 40, 120)

    cmd, env, cleanup = spawn_mux(mux, nvim_sh, tmpdir, use_perf=True)
    proc = subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=subprocess.PIPE, env=env, close_fds=True)
    os.close(slave)

    bytes_out = 0
    init_end = time.perf_counter() + 0.8
    while time.perf_counter() < init_end:
        r, _, _ = select.select([master], [], [], 0.05)
        if master in r:
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                bytes_out += len(data)
            except OSError:
                break

    # 30x Ctrl+D (scroll down) then 30x Ctrl+U (scroll up)
    lats = []
    seq = [b"\x04"] * 30 + [b"\x15"] * 30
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
                    lats.append((time.perf_counter_ns() - t0) / 1000.0)
                    break
        time.sleep(0.01)
        while True:
            r, _, _ = select.select([master], [], [], 0.002)
            if master not in r:
                break
            try:
                data = os.read(master, 65536)
                if not data:
                    break
                bytes_out += len(data)
            except OSError:
                break

    os.write(master, b":qa!\r")
    drain_end = time.perf_counter() + 2.0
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
    cleanup()
    shutil.rmtree(tmpdir, ignore_errors=True)
    lats.sort()
    n = max(1, len(lats))
    return {
        "p50": statistics.median(lats) if lats else 0.0,
        "p90": lats[min(n - 1, int(n * 0.90))] if lats else 0.0,
        "bytes": bytes_out,
        "perf": parse_perf(stderr.decode("utf-8", errors="replace")),
    }


def measure_scrollback_wheel(mux: str):
    tmpdir = tempfile.mkdtemp(prefix=f"bench3_wheel_{mux}_")
    wheel_py = os.path.join(tmpdir, "wheel.py")
    with open(wheel_py, "w") as f:
        f.write(
            "#!/usr/bin/env python3\n"
            "import os, sys, tty\n"
            "for i in range(1, 10001):\n"
            "    sys.stdout.write(f'line {i:05d} ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\\n')\n"
            "sys.stdout.write('READY_SCROLL\\n')\n"
            "sys.stdout.flush()\n"
            "tty.setraw(0)\n"
            "while True:\n"
            "    b = os.read(0, 64)\n"
            "    if not b or b'\\x04' in b:\n"
            "        break\n"
        )
    os.chmod(wheel_py, 0o755)

    master, slave = pty.openpty()
    set_winsize(slave, 40, 120)
    set_winsize(master, 40, 120)

    cmd, env, cleanup = spawn_mux(mux, wheel_py, tmpdir, use_perf=True)
    proc = subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=subprocess.PIPE, env=env, close_fds=True)
    os.close(slave)

    buf = b""
    deadline = time.perf_counter() + 5.0
    while b"READY_SCROLL" not in buf and time.perf_counter() < deadline:
        r, _, _ = select.select([master], [], [], 0.05)
        if master in r:
            buf += os.read(master, 65536)
    while True:
        r, _, _ = select.select([master], [], [], 0.05)
        if master not in r:
            break
        os.read(master, 65536)

    # 30x SGR Wheel Up (\x1b[<64;20;20M) then 30x SGR Wheel Down (\x1b[<65;20;20M)
    lats = []
    bytes_out = 0
    seq = [b"\x1b[<64;20;20M"] * 30 + [b"\x1b[<65;20;20M"] * 30
    for evt in seq:
        t0 = time.perf_counter_ns()
        os.write(master, evt)
        end_t = time.perf_counter() + 0.5
        while time.perf_counter() < end_t:
            r, _, _ = select.select([master], [], [], 0.05)
            if master in r:
                data = os.read(master, 65536)
                bytes_out += len(data)
                if data:
                    lats.append((time.perf_counter_ns() - t0) / 1000.0)
                    break
        time.sleep(0.01)

    if mux == "tmux":
        os.write(master, b"q")
    os.write(master, b"\x04")
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
    os.close(master)
    _, stderr = proc.communicate()
    cleanup()
    shutil.rmtree(tmpdir, ignore_errors=True)
    lats.sort()
    n = max(1, len(lats))
    return {
        "p50": statistics.median(lats) if lats else 0.0,
        "p90": lats[min(n - 1, int(n * 0.90))] if lats else 0.0,
        "bytes": bytes_out,
        "perf": parse_perf(stderr.decode("utf-8", errors="replace")),
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only-scroll", action="store_true")
    args = ap.parse_args()
    muxes = ["smux", "tmux", "zellij"]
    if args.only_scroll:
        session_rs = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "src", "mux", "session.rs"))
        print("=== neovim_scroll_up_down (30x Ctrl+D + 30x Ctrl+U on session.rs) ===")
        for m in muxes:
            r = measure_nvim_scroll(m, session_rs)
            p = r["perf"]
            print(
                f"  {m:8s} | p50={r['p50']:7.1f}us | p90={r['p90']:7.1f}us | "
                f"bytes={r['bytes']:9,.0f} | task-clock={p.get('task-clock', 0.0):6.2f}ms | cycles={p.get('cycles', 0):13,.0f}"
            )
        print("\n=== scrollback_wheel_up_down (10k lines + 30x WheelUp + 30x WheelDown) ===")
        for m in muxes:
            r = measure_scrollback_wheel(m)
            p = r["perf"]
            print(
                f"  {m:8s} | p50={r['p50']:7.1f}us | p90={r['p90']:7.1f}us | "
                f"bytes={r['bytes']:9,.0f} | task-clock={p.get('task-clock', 0.0):6.2f}ms | cycles={p.get('cycles', 0):13,.0f}"
            )
        return
    print("=== Binary Size ===")
    for m, p in [("smux", SMUX_BIN), ("tmux", TMUX_BIN), ("zellij", ZELLIJ_BIN)]:
        print(f"  {m:8s}: {os.path.getsize(p) / 1024:.1f} KiB")

    s_idle = "/tmp/bench3_idle.sh"
    with open(s_idle, "w") as f:
        f.write("#!/bin/sh\nsleep 1.5\n")
    os.chmod(s_idle, 0o755)

    s_flood = "/tmp/bench3_ascii.sh"
    with open(s_flood, "w") as f:
        f.write(
            "#!/bin/sh\n"
            "python3 -c '"
            "line = (\"\\x1b[32mINFO\\x1b[0m \" + \"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\" * 3)[:120] + \"\\n\"; "
            "import sys; w = sys.stdout.buffer.write; "
            "[w((line * 500).encode()) for _ in range(1000)]"
            "'\n"
        )
    os.chmod(s_flood, 0o755)

    for title, script in [("idle_wakeups (1.5s)", s_idle), ("ascii_flood (60 MB)", s_flood)]:
        print(f"\n=== {title} (median of 3 runs) ===")
        for m in muxes:
            rs = [run_workload(m, script) for _ in range(3)]
            wall = statistics.median(r["wall"] for r in rs)
            tclk = statistics.median(r["perf"].get("task-clock", 0.0) for r in rs)
            cyc = statistics.median(r["perf"].get("cycles", 0) for r in rs)
            ins = statistics.median(r["perf"].get("instructions", 0) for r in rs)
            byt = statistics.median(r["bytes"] for r in rs)
            print(f"  {m:8s} | wall={wall:6.3f}s | task-clock={tclk:7.2f}ms | cycles={cyc:13,.0f} | insn={ins:14,.0f} | bytes={byt:9,.0f}")

    print("\n=== typing_latency (100 raw keystrokes, us) ===")
    for m in muxes:
        t = measure_typing(m, 100)
        print(f"  {m:8s} | min={t['min']:7.1f} | p50={t['p50']:7.1f} | p90={t['p90']:7.1f} | p99={t['p99']:7.1f}")

    target_rs = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "src", "term", "cursor.rs"))
    print("\n=== neovim_lsp_interactive (interleaved 3 rounds after warmup, user nvim + LSP) ===")
    # Warmup rust-analyzer cache once so the first measured multiplexer isn't penalized
    _ = measure_nvim("smux", target_rs)
    orders = [
        ["smux", "tmux", "zellij"],
        ["tmux", "zellij", "smux"],
        ["zellij", "smux", "tmux"],
    ]
    nv_results = {m: [] for m in muxes}
    for order in orders:
        for m in order:
            nv_results[m].append(measure_nvim(m, target_rs))

    for m in muxes:
        rs = nv_results[m]
        p50 = statistics.mean(r["p50"] for r in rs)
        p90 = statistics.mean(r["p90"] for r in rs)
        tclk = statistics.mean(r["perf"].get("task-clock", 0.0) for r in rs)
        cyc = statistics.mean(r["perf"].get("cycles", 0) for r in rs)
        print(
            f"  {m:8s} | key_p50={p50:7.1f}us | key_p90={p90:8.1f}us | "
            f"task-clock={tclk:7.2f}ms | cycles={cyc:14,.0f}"
        )

    for p in (s_idle, s_flood):
        try:
            os.remove(p)
        except OSError:
            pass


if __name__ == "__main__":
    main()

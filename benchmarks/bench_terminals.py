#!/usr/bin/env python3
"""
5-Terminal x 4-Multiplexer Wayland vtebench Matrix Harness.

Runs all 5 Wayland terminal emulators (`foot`, `alacritty`, `ghostty`, `kitty`,
`wezterm`) under isolated, normalized configs (identical `Noto Sans Mono` 11pt,
zero window padding, no decorations, 10,000-line scrollback, isolated
`$XDG_CONFIG_HOME` / `$XDG_STATE_HOME` / `$HOME/.config` bypass) normalized to
40x120 cells (using `niri` floating window sizing when running under `niri`),
across `{none, smux, tmux, zellij}`, and outputs a Markdown table + CSV.
"""

import argparse
import csv
import json
import os
import shutil
import statistics
import subprocess
import tempfile
import time
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_SMUX = os.path.abspath(os.path.join(HERE, "..", "target", "release", "smux"))
DEFAULT_VTEBENCH = os.path.expanduser(
    "~/Repositories/devtool/console/vtebench/target/release/vtebench"
)
DEFAULT_BENCHDIR = os.path.expanduser(
    "~/Repositories/devtool/console/vtebench/benchmarks"
)
RESULTS_DIR = os.path.join(HERE, "results")

TERMINALS = ["foot", "alacritty", "ghostty", "kitty", "wezterm"]
MUXES = ["none", "smux", "tmux", "zellij"]
WORKLOADS = [
    "cursor_motion",
    "dense_cells",
    "light_cells",
    "medium_cells",
    "sync_medium_cells",
    "scrolling",
    "scrolling_fullscreen",
    "unicode",
]

FONT_FAMILY = "Noto Sans Mono"
FONT_SIZE = 11
TARGET_COLS = 120
TARGET_ROWS = 40

# Floating pixel sizes on 96-DPI-equivalent Wayland scale yielding exact 40x120 cells
# under Noto Sans Mono 11pt (`foot`/`alacritty` 21px row height vs `ghostty`/`kitty`/`wezterm` 20px).
NIRI_WINDOW_PX = {
    "foot": (1080, 840),
    "alacritty": (1080, 840),
    "ghostty": (1080, 800),
    "kitty": (1080, 800),
    "wezterm": (1080, 800),
}


def terminal_cmd(term: str, tmpdir: str, inner_cmd: list[str]) -> list[str]:
    if term == "foot":
        cfg = os.path.join(tmpdir, "foot.ini")
        with open(cfg, "w") as f:
            f.write(
                "[main]\n"
                f"font={FONT_FAMILY}:size={FONT_SIZE}\n"
                "pad=0x0\n"
                f"initial-window-size-chars={TARGET_COLS}x{TARGET_ROWS}\n"
                "[csd]\n"
                "preferred=none\n"
                "[scrollback]\n"
                "lines=10000\n"
            )
        return ["foot", "-c", cfg, "-W", f"{TARGET_COLS}x{TARGET_ROWS}", *inner_cmd]

    if term == "alacritty":
        cfg = os.path.join(tmpdir, "alacritty.toml")
        with open(cfg, "w") as f:
            f.write(
                "[window]\n"
                f"dimensions = {{ columns = {TARGET_COLS}, lines = {TARGET_ROWS} }}\n"
                "padding = { x = 0, y = 0 }\n"
                'decorations = "None"\n'
                "[font]\n"
                f"size = {float(FONT_SIZE)}\n"
                f'normal = {{ family = "{FONT_FAMILY}" }}\n'
                "[scrolling]\n"
                "history = 10000\n"
            )
        return ["alacritty", "--config-file", cfg, "-e", *inner_cmd]

    if term == "ghostty":
        cfg = os.path.join(tmpdir, "ghostty.conf")
        with open(cfg, "w") as f:
            f.write(
                f"font-family = {FONT_FAMILY}\n"
                f"font-size = {FONT_SIZE}\n"
                f"window-width = {TARGET_COLS}\n"
                f"window-height = {TARGET_ROWS}\n"
                "window-padding-x = 0\n"
                "window-padding-y = 0\n"
                "window-decoration = none\n"
                "confirm-close-surface = false\n"
                "wait-after-command = false\n"
                "config-default-files = false\n"
            )
        return [
            "ghostty",
            "--config-default-files=false",
            f"--config-file={cfg}",
            "--gtk-single-instance=false",
            "--confirm-close-surface=false",
            "--wait-after-command=false",
            "-e",
            *inner_cmd,
        ]

    if term == "kitty":
        return [
            "kitty",
            "--config",
            "NONE",
            "-o",
            "remember_window_size=no",
            "-o",
            f"initial_window_width={TARGET_COLS}c",
            "-o",
            f"initial_window_height={TARGET_ROWS}c",
            "-o",
            f"font_family={FONT_FAMILY}",
            "-o",
            f"font_size={float(FONT_SIZE)}",
            "-o",
            "window_padding_width=0",
            "-o",
            "hide_window_decorations=yes",
            "-o",
            "scrollback_lines=10000",
            "-o",
            "confirm_os_window_close=0",
            *inner_cmd,
        ]

    if term == "wezterm":
        cfg = os.path.join(tmpdir, "wezterm.lua")
        with open(cfg, "w") as f:
            f.write(
                'local wezterm = require("wezterm")\n'
                "return {\n"
                f'  font = wezterm.font("{FONT_FAMILY}"),\n'
                f"  font_size = {float(FONT_SIZE)},\n"
                f"  initial_cols = {TARGET_COLS},\n"
                f"  initial_rows = {TARGET_ROWS},\n"
                "  window_padding = { left = 0, right = 0, top = 0, bottom = 0 },\n"
                "  enable_tab_bar = false,\n"
                '  window_decorations = "NONE",\n'
                "  scrollback_lines = 10000,\n"
                '  window_close_confirmation = "NeverPrompt",\n'
                "  check_for_updates = false,\n"
                "}\n"
            )
        return [
            "wezterm",
            "--config-file",
            cfg,
            "start",
            "--always-new-process",
            "--",
            *inner_cmd,
        ]

    raise ValueError(f"unsupported terminal: {term}")


def normalize_niri_window(pid: int, term: str):
    if not (os.environ.get("NIRI_SOCKET") and shutil.which("niri")):
        return
    w_px, h_px = NIRI_WINDOW_PX[term]
    seen = False
    for _ in range(60):
        try:
            raw = subprocess.check_output(
                ["niri", "msg", "-j", "windows"], stderr=subprocess.DEVNULL
            )
            wins = json.loads(raw)
        except Exception:
            break
        hit = next((w for w in wins if w.get("pid") == pid), None)
        if hit is not None:
            if not seen:
                seen = True
                time.sleep(0.15)
                continue
            wid = str(hit["id"])
            if hit.get("is_floating") and hit.get("layout", {}).get("window_size") == [w_px, h_px]:
                return
            subprocess.run(
                ["niri", "msg", "action", "move-window-to-floating", "--id", wid],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            time.sleep(0.05)
            for action in (
                ["set-window-width", "--id", wid, str(w_px)],
                ["set-window-height", "--id", wid, str(h_px)],
            ):
                subprocess.run(
                    ["niri", "msg", "action", *action],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
        time.sleep(0.05)


def parse_dat_mean(dat_path: str) -> float:
    with open(dat_path) as f:
        lines = [line.split() for line in f if line.strip()]
    if len(lines) < 2:
        return 0.0
    vals = []
    for row in lines[1:]:
        if row and row[0] != "_":
            try:
                vals.append(float(row[0]))
            except ValueError:
                pass
    return statistics.mean(vals) if vals else 0.0


def run_cell(
    term: str,
    mux: str,
    smux_bin: str,
    vtebench: str,
    benchdir: str,
    max_secs: int,
    warmup: int,
    timeout: float,
    workloads: list[str],
) -> tuple[str, dict[str, float]]:
    tmpdir = tempfile.mkdtemp(prefix=f"vtb_term_{term}_{mux}_")
    xdg_cfg = os.path.join(tmpdir, "xdg_config")
    xdg_state = os.path.join(tmpdir, "xdg_state")
    os.makedirs(xdg_cfg, exist_ok=True)
    os.makedirs(xdg_state, exist_ok=True)

    size_file = os.path.join(tmpdir, "size.txt")
    ready_file = os.path.join(tmpdir, "ready")
    wrapper = os.path.join(tmpdir, "run_vtebench.sh")
    lines = [
        "#!/bin/sh",
        "sleep 0.25",
        f"stty size > {size_file} 2>/dev/null || true",
    ]
    for wl in workloads:
        dat = os.path.join(tmpdir, f"{wl}.dat")
        lines.append(
            f"{vtebench} -b {benchdir}/{wl} --max-secs {max_secs} "
            f"--warmup {warmup} --silent --dat {dat}"
        )
    lines.append("exit 0")
    with open(wrapper, "w") as f:
        f.write("\n".join(lines) + "\n")
    os.chmod(wrapper, 0o755)

    env = os.environ.copy()
    env["SHELL"] = wrapper
    env["XDG_CONFIG_HOME"] = xdg_cfg
    env["XDG_STATE_HOME"] = xdg_state
    uid = f"{os.getpid()}_{time.time_ns()}"
    cleanup = lambda: None

    launch_lines = [
        "#!/bin/sh",
        "i=0",
        f'while [ ! -f "{ready_file}" ] && [ "$i" -lt 150 ]; do',
        "  i=$((i + 1))",
        "  sleep 0.02",
        "done",
    ]

    if mux == "none":
        launch_lines.append(f'exec "{wrapper}"')
    elif mux == "smux":
        sock = os.path.join(tmpdir, f"smux_{uid}.sock")
        env["SMUX_SOCK"] = sock
        launch_lines.append(
            f'exec /usr/bin/env SHELL="{wrapper}" SMUX_SOCK="{sock}" '
            f'XDG_CONFIG_HOME="{xdg_cfg}" "{smux_bin}"'
        )
    elif mux == "tmux":
        env["TMUX_TMPDIR"] = tmpdir
        sock = f"tmux_{uid}"
        tconf = os.path.join(tmpdir, "tmux.conf")
        with open(tconf, "w") as f:
            f.write("set -g mouse on\nset -g history-limit 10000\n")
        launch_lines.append(
            f'exec /usr/bin/env TMUX_TMPDIR="{tmpdir}" /usr/bin/tmux '
            f'-L "{sock}" -f "{tconf}" new-session "{wrapper}"'
        )
        cleanup = lambda: subprocess.run(
            ["/usr/bin/tmux", "-L", sock, "kill-server"],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    elif mux == "zellij":
        cfg = os.path.join(tmpdir, "zellij.kdl")
        with open(cfg, "w") as f:
            f.write(
                f'default_shell "{wrapper}"\n'
                "show_startup_tips false\n"
                "show_release_notes false\n"
                "pane_frames false\n"
            )
        sess = f"zj_{uid}"
        env["ZELLIJ_CONFIG_FILE"] = cfg
        launch_lines.append(
            f'exec /usr/bin/env ZELLIJ_CONFIG_FILE="{cfg}" '
            f'XDG_CONFIG_HOME="{xdg_cfg}" XDG_STATE_HOME="{xdg_state}" '
            f'/usr/bin/zellij --config "{cfg}" -s "{sess}"'
        )
        cleanup = lambda: subprocess.run(
            ["/usr/bin/zellij", "delete-session", sess, "--force"],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    else:
        raise ValueError(f"unsupported mux: {mux}")

    launcher = os.path.join(tmpdir, "launch.sh")
    with open(launcher, "w") as f:
        f.write("\n".join(launch_lines) + "\n")
    os.chmod(launcher, 0o755)

    cmd = terminal_cmd(term, tmpdir, [launcher])
    t0 = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        env=env,
        close_fds=True,
    )
    normalize_niri_window(proc.pid, term)
    with open(ready_file, "w") as f:
        f.write("ok\n")
    try:
        _, stderr = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        proc.kill()
        _, stderr = proc.communicate()
    elapsed = time.perf_counter() - t0
    cleanup()

    dims = "unknown"
    if os.path.exists(size_file):
        parts = open(size_file).read().strip().split()
        if len(parts) == 2:
            dims = f"{parts[0]}x{parts[1]}"

    means: dict[str, float] = {}
    for wl in workloads:
        dat = os.path.join(tmpdir, f"{wl}.dat")
        means[wl] = parse_dat_mean(dat) if os.path.exists(dat) else 0.0

    missing = [wl for wl, v in means.items() if v == 0.0]
    if missing:
        err_msg = stderr.decode("utf-8", errors="replace").strip()
        print(
            f"  WARNING {term}/{mux} ({dims}) missing {missing} (rc={proc.returncode}, {elapsed:.1f}s): {err_msg}",
            flush=True,
        )
    else:
        print(f"  {term:10s} {mux:7s} [{dims}] done in {elapsed:.1f}s", flush=True)

    shutil.rmtree(tmpdir, ignore_errors=True)
    return dims, means


def main():
    ap = argparse.ArgumentParser(description="5-Terminal x 4-Mux Wayland vtebench Matrix")
    ap.add_argument("--terminals", default=",".join(TERMINALS))
    ap.add_argument("--muxes", default=",".join(MUXES))
    ap.add_argument("--workloads", default=",".join(WORKLOADS))
    ap.add_argument("--smux-bin", default=DEFAULT_SMUX)
    ap.add_argument("--vtebench", default=DEFAULT_VTEBENCH)
    ap.add_argument("--benchmarks", default=DEFAULT_BENCHDIR)
    ap.add_argument("--max-secs", type=int, default=4)
    ap.add_argument("--warmup", type=int, default=1)
    ap.add_argument("--timeout", type=float, default=180.0)
    args = ap.parse_args()

    terms = [t.strip() for t in args.terminals.split(",") if t.strip()]
    muxes = [m.strip() for m in args.muxes.split(",") if m.strip()]
    workloads = [w.strip() for w in args.workloads.split(",") if w.strip()]

    ts = datetime.now().strftime("%Y%m%d_%H%M%S")
    os.makedirs(RESULTS_DIR, exist_ok=True)
    csv_path = os.path.join(RESULTS_DIR, f"terminals_{ts}.csv")

    rows = []
    for term in terms:
        for mux in muxes:
            dims, means = run_cell(
                term,
                mux,
                args.smux_bin,
                args.vtebench,
                args.benchmarks,
                args.max_secs,
                args.warmup,
                args.timeout,
                workloads,
            )
            row = {"terminal": term, "mux": mux, "dims": dims, **means}
            rows.append(row)

    with open(csv_path, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=["terminal", "mux", "dims", *workloads])
        w.writeheader()
        w.writerows(rows)

    print("\n| Terminal | Mux | Size | " + " | ".join(f"`{wl}`" for wl in workloads) + " |")
    print("| :--- | :--- | ---: | " + " | ".join("---:" for _ in workloads) + " |")
    for r in rows:
        vals = " | ".join(f"{r[wl]:.2f}" for wl in workloads)
        print(f"| `{r['terminal']}` | `{r['mux']}` | {r['dims']} | {vals} |")
    print(f"\nSaved: {csv_path}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Synthetic CEF startup regression diagnostic & isolated reproducer for issue #9.

Checks whether `linux-wallpaperengine` exhibits the upstream #628 / CEF #4066
dynamic-linkage order defect (`libc` directly linked ahead of transitive `libcef.so`)
and, when explicitly given an isolated headless Sway + Xwayland environment JSON,
runs the unmodified stock renderer on synthetic local `web` and `scene` fixtures.

Safety & isolation contract:
- Never reads Steam libraries, Workshop items, user config, or live session services.
- Never sets `LD_PRELOAD`, alters packaging flags, or disables the browser sandbox.
- `--static-only` (default) inspects binaries read-only without executing the renderer.
- `--isolated-run` refuses live desktops, non-HEADLESS outputs, inherited `NIRI_SOCKET`,
  non-private `XDG_RUNTIME_DIR`, or real audio, and verifies `/proc/<pid>/environ` on
  each spawned renderer child before accepting results.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import resource
import shutil
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from collections.abc import Mapping
from typing import Any

DEFAULT_RENDERER = "/usr/bin/linux-wallpaperengine"
DEFAULT_TIMEOUT_SECS = 8.0
DEFAULT_SCREENSHOT_DELAY = 20

SYNTHETIC_WEB_HTML = (
    "<!doctype html><meta charset=\"utf-8\">"
    "<title>Synthetic CEF startup diagnostic</title>"
    "<body style=\"background-color:#125f4a;color:white\">"
    "<h1>Synthetic renderer check</h1></body>"
)

SYNTHETIC_SCENE_JSON = {
    "camera": {"center": "0 0 0", "eye": "0 0 1", "up": "0 1 0"},
    "general": {
        "orthogonalprojection": {"width": 1024, "height": 768},
        "clearcolor": "0.4 0.2 0.7",
    },
    "objects": [],
}

SAFE_GUIDANCE = (
    "Scene and video wallpapers are unaffected. Wait for an upstream "
    "linux-wallpaperengine link-order fix (https://github.com/Almamu/linux-wallpaperengine/issues/628); "
    "do not disable the browser sandbox or set global loader overrides."
)


def repo_root() -> pathlib.Path:
    return pathlib.Path(__file__).resolve().parents[1]


def find_gallery_binary(explicit: str | None) -> pathlib.Path | None:
    if explicit:
        path = pathlib.Path(explicit).resolve()
        if not path.is_file():
            raise FileNotFoundError(f"wpe-gallery binary not found: {path}")
        return path
    candidates = []
    cargo_target = os.environ.get("CARGO_TARGET_DIR")
    if cargo_target:
        base = pathlib.Path(cargo_target)
        candidates.extend([base / "release/wpe-gallery", base / "debug/wpe-gallery"])
    root = repo_root()
    candidates.extend([root / "target/release/wpe-gallery", root / "target/debug/wpe-gallery"])
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate.resolve()
    return None


def run_static_diagnostic(
    renderer_path: pathlib.Path,
    gallery_bin: pathlib.Path | None,
) -> dict[str, Any]:
    if gallery_bin is None:
        raise RuntimeError(
            "No built wpe-gallery binary found. Build it first or pass --gallery-bin PATH."
        )
    proc = subprocess.run(
        [str(gallery_bin), "--diagnose-renderer", str(renderer_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"wpe-gallery --diagnose-renderer failed ({proc.returncode}): {proc.stderr.strip()}"
        )
    return json.loads(proc.stdout)


def create_synthetic_fixtures(root: pathlib.Path) -> dict[str, pathlib.Path]:
    web_dir = root / "web"
    scene_dir = root / "scene"
    assets_dir = root / "assets"
    web_dir.mkdir(parents=True, exist_ok=True)
    scene_dir.mkdir(parents=True, exist_ok=True)
    assets_dir.mkdir(parents=True, exist_ok=True)

    (web_dir / "project.json").write_text(
        json.dumps(
            {
                "title": "Synthetic Web Diagnostic",
                "type": "web",
                "file": "index.html",
            }
        ),
        encoding="utf-8",
    )
    (web_dir / "index.html").write_text(SYNTHETIC_WEB_HTML, encoding="utf-8")

    (scene_dir / "project.json").write_text(
        json.dumps(
            {
                "title": "Synthetic Scene Baseline",
                "type": "scene",
                "file": "scene.json",
            }
        ),
        encoding="utf-8",
    )
    (scene_dir / "scene.json").write_text(
        json.dumps(SYNTHETIC_SCENE_JSON), encoding="utf-8"
    )
    return {"web": web_dir, "scene": scene_dir, "assets": assets_dir}


def _normalize_display_num(value: str) -> str:
    stripped = value.strip()
    if stripped.startswith(":"):
        return stripped.split(".", 1)[0]
    return stripped


def validate_isolated_env(env: Mapping[str, str]) -> tuple[dict[str, str], str]:
    """Validates an isolated headless Sway + Xwayland environment JSON.

    Refuses the live user runtime directory, non-0700 runtime dirs, symlinks or
    path traversals on sockets, inherited NIRI_SOCKET/LD_PRELOAD, live DISPLAY,
    external D-Bus buses, or any non-HEADLESS output.
    """
    if env.get("NIRI_SOCKET"):
        raise ValueError("Refusing environment with inherited NIRI_SOCKET")
    if env.get("LD_PRELOAD"):
        raise ValueError("Refusing environment with LD_PRELOAD set")

    runtime_raw = env.get("XDG_RUNTIME_DIR", "")
    if not runtime_raw or not os.path.isabs(runtime_raw):
        raise ValueError("Explicit absolute XDG_RUNTIME_DIR required")
    runtime = pathlib.Path(runtime_raw).resolve()
    live_runtime = pathlib.Path(f"/run/user/{os.getuid()}").resolve()
    if runtime == live_runtime:
        raise ValueError("Refusing live user XDG_RUNTIME_DIR; private runtime required")
    mode = stat.S_IMODE(runtime.stat().st_mode)
    if mode != 0o700:
        raise ValueError(f"Private XDG_RUNTIME_DIR must be mode 0700 (got {oct(mode)})")

    dbus_addr = env.get("DBUS_SESSION_BUS_ADDRESS", "")
    if dbus_addr:
        if ";" in dbus_addr:
            raise ValueError("Refusing multi-entry DBUS_SESSION_BUS_ADDRESS list")
        if not dbus_addr.startswith("unix:path="):
            raise ValueError("DBUS_SESSION_BUS_ADDRESS must use a private unix:path= socket")
        bus_raw = pathlib.Path(dbus_addr.removeprefix("unix:path=").split(",", 1)[0])
        if bus_raw.is_symlink():
            raise ValueError("Refusing symlinked DBUS_SESSION_BUS_ADDRESS socket")
        bus_path = bus_raw.resolve()
        if not bus_path.is_relative_to(runtime) or not bus_path.is_socket():
            raise ValueError(
                "Refusing DBUS_SESSION_BUS_ADDRESS outside the private XDG_RUNTIME_DIR or missing socket"
            )

    wayland = env.get("WAYLAND_DISPLAY", "")
    swaysock = env.get("SWAYSOCK", "")
    display = env.get("DISPLAY", "")
    if not wayland or not swaysock:
        raise ValueError("Explicit WAYLAND_DISPLAY and SWAYSOCK required")
    if "/" in wayland or wayland in (".", ".."):
        raise ValueError("WAYLAND_DISPLAY must be a plain socket filename inside XDG_RUNTIME_DIR")
    wl_path = runtime / wayland
    if wl_path.is_symlink() or wl_path.resolve().parent != runtime or not wl_path.is_socket():
        raise ValueError("WAYLAND_DISPLAY socket not found inside the private XDG_RUNTIME_DIR")

    sway_raw = pathlib.Path(swaysock)
    if (
        sway_raw.is_symlink()
        or sway_raw.resolve().parent != runtime
        or not sway_raw.is_socket()
    ):
        raise ValueError("SWAYSOCK must be a non-symlink socket inside the private XDG_RUNTIME_DIR")

    if not display.startswith(":") or not display[1:].isdigit():
        raise ValueError("Explicit private Xwayland DISPLAY (e.g. :1) required")
    live_display = os.environ.get("DISPLAY", "")
    if live_display and _normalize_display_num(display) == _normalize_display_num(live_display):
        raise ValueError("Refusing DISPLAY matching the caller's live session DISPLAY")
    x11_sock = pathlib.Path(f"/tmp/.X11-unix/X{display[1:]}")
    if not x11_sock.is_socket():
        raise ValueError(f"Private Xwayland socket not found: {x11_sock}")

    swaymsg_env = {
        "PATH": env.get("PATH", "/usr/bin:/bin"),
        "XDG_RUNTIME_DIR": str(runtime),
        "SWAYSOCK": str(sway_raw.resolve()),
    }
    outputs_raw = subprocess.check_output(
        ["swaymsg", "-t", "get_outputs"],
        env=swaymsg_env,
        text=True,
    )
    outputs = json.loads(outputs_raw)
    if not outputs or not all(o.get("name", "").startswith("HEADLESS-") for o in outputs):
        raise ValueError("Refusing compositor with non-HEADLESS outputs")
    output_name = str(outputs[0]["name"])

    sanitized: dict[str, str] = {
        "PATH": env.get("PATH", "/usr/bin:/bin"),
        "LANG": env.get("LANG", "C.UTF-8"),
        "XDG_RUNTIME_DIR": str(runtime),
        "WAYLAND_DISPLAY": wayland,
        "SWAYSOCK": str(sway_raw.resolve()),
        "DISPLAY": display,
        "XDG_SESSION_TYPE": "wayland",
        "ALSA_CONFIG_PATH": "/dev/null",
        "SDL_AUDIODRIVER": "dummy",
        "PULSE_SERVER": f"unix:{runtime / 'no-pulse'}",
    }
    for key in (
        "DBUS_SESSION_BUS_ADDRESS",
        "VK_DRIVER_FILES",
        "__EGL_VENDOR_LIBRARY_FILENAMES",
        "__GLX_VENDOR_LIBRARY_NAME",
        "MESA_LOADER_DRIVER_OVERRIDE",
        "LIBGL_ALWAYS_SOFTWARE",
        "LP_NUM_THREADS",
        "OMP_NUM_THREADS",
    ):
        val = env.get(key)
        if val:
            sanitized[key] = val
    return sanitized, output_name


def _start_private_dbus(
    scratch: pathlib.Path,
) -> tuple[subprocess.Popen[bytes], str]:
    bus_sock = scratch / "dbus-session.sock"
    conf = scratch / "private-dbus.conf"
    conf.write_text(
        "<busconfig>\n"
        "  <type>session</type>\n"
        f"  <listen>unix:path={bus_sock}</listen>\n"
        "  <auth>EXTERNAL</auth>\n"
        "  <policy context=\"default\">\n"
        "    <allow send_destination=\"*\" eavesdrop=\"true\"/>\n"
        "    <allow eavesdrop=\"true\"/>\n"
        "    <allow own=\"*\"/>\n"
        "  </policy>\n"
        "</busconfig>\n",
        encoding="utf-8",
    )
    proc = subprocess.Popen(
        ["dbus-daemon", "--config-file", str(conf), "--nofork", "--print-address=1"],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    assert proc.stdout is not None
    addr = proc.stdout.readline().decode("utf-8", errors="replace").strip()
    if not addr or not bus_sock.is_socket():
        proc.terminate()
        raise RuntimeError("Failed to start private dbus-daemon for isolated trial")
    return proc, addr


def _read_proc_environ(pid: int) -> list[bytes] | None:
    try:
        raw = pathlib.Path(f"/proc/{pid}/environ").read_bytes()
    except OSError:
        return None
    if not raw:
        return None
    return raw.split(b"\0")


def _verify_proc_environ(pid: int, expected: Mapping[str, str]) -> bool | None:
    entries_list = _read_proc_environ(pid)
    if entries_list is None:
        return None
    entries = set(entries_list)
    required = [
        "XDG_RUNTIME_DIR",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "HOME",
        "XDG_CONFIG_HOME",
        "ALSA_CONFIG_PATH",
        "SDL_AUDIODRIVER",
        "PULSE_SERVER",
    ]
    if "DBUS_SESSION_BUS_ADDRESS" in expected:
        required.append("DBUS_SESSION_BUS_ADDRESS")
    for key in required:
        if f"{key}={expected[key]}".encode() not in entries:
            return False
    for entry in entries:
        if entry.startswith((b"NIRI_SOCKET=", b"LD_PRELOAD=")):
            return False
    return True


def _collect_process_tree(root_pid: int) -> list[int]:
    pids: list[int] = []
    stack = [root_pid]
    seen: set[int] = set()
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        pids.append(pid)
        try:
            task_dir = pathlib.Path(f"/proc/{pid}/task")
            for tid_entry in task_dir.iterdir():
                children_file = tid_entry / "children"
                try:
                    for tok in children_file.read_text().split():
                        if tok.isdigit():
                            stack.append(int(tok))
                except OSError:
                    continue
        except OSError:
            continue
    return pids


def _verify_process_tree_environ(root_pid: int, expected: Mapping[str, str]) -> bool | None:
    """Returns True if >=1 live process in the tree was read and ALL of them pass,
    False if any live process violated isolation, or None if no process could be read."""
    checked = 0
    for pid in _collect_process_tree(root_pid):
        res = _verify_proc_environ(pid, expected)
        if res is False:
            return False
        if res is True:
            checked += 1
    return True if checked > 0 else None


def _inspect_png_stdlib(path: pathlib.Path) -> dict[str, Any]:
    try:
        data = path.read_bytes()
    except OSError as err:
        return {"exists": False, "non_blank": False, "reason": f"read error: {err}"}
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        return {"exists": True, "non_blank": False, "reason": "not a PNG file"}
    pos = 8
    width = height = bit_depth = color_type = 0
    compression = filter_method = interlace = -1
    idat = bytearray()
    while pos + 8 <= len(data):
        length, chunk_type = struct.unpack(">I4s", data[pos : pos + 8])
        chunk_end = pos + 8 + length
        if chunk_end + 4 > len(data):
            return {"exists": True, "non_blank": False, "reason": "truncated PNG chunk"}
        chunk = data[pos + 8 : chunk_end]
        pos = chunk_end + 4
        if chunk_type == b"IHDR" and len(chunk) == 13:
            width, height, bit_depth, color_type, compression, filter_method, interlace = (
                struct.unpack(">IIBBBBB", chunk)
            )
        elif chunk_type == b"IDAT":
            idat.extend(chunk)
        elif chunk_type == b"IEND":
            break
    if (
        width <= 0
        or height <= 0
        or bit_depth != 8
        or color_type not in (2, 6)
        or compression != 0
        or filter_method != 0
        or interlace != 0
    ):
        return {
            "exists": True,
            "width": width,
            "height": height,
            "non_blank": False,
            "reason": "unsupported or invalid PNG IHDR",
        }
    bpp = 3 if color_type == 2 else 4
    stride = width * bpp
    try:
        raw = zlib.decompress(bytes(idat))
    except zlib.error as err:
        return {"exists": True, "non_blank": False, "reason": f"corrupt PNG stream: {err}"}
    if len(raw) != height * (stride + 1):
        return {"exists": True, "non_blank": False, "reason": "truncated PNG image data"}
    prev = bytearray(stride)
    non_black = False
    center_rgb: list[int] | None = None
    idx = 0
    for y in range(height):
        flt = raw[idx]
        idx += 1
        row = bytearray(raw[idx : idx + stride])
        idx += stride
        if flt == 0:
            pass
        elif flt == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif flt == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif flt == 3:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif flt == 4:
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                row[i] = (row[i] + pr) & 0xFF
        else:
            return {"exists": True, "non_blank": False, "reason": f"invalid PNG filter {flt}"}
        if not non_black:
            for x in range(0, stride, bpp):
                if row[x] or row[x + 1] or row[x + 2]:
                    non_black = True
                    break
        if y == height // 2:
            cx = (width // 2) * bpp
            center_rgb = [row[cx], row[cx + 1], row[cx + 2]]
        prev = row
    return {
        "exists": True,
        "width": width,
        "height": height,
        "center_rgb": center_rgb,
        "non_blank": non_black,
    }


def inspect_png_non_blank(path: pathlib.Path) -> dict[str, Any]:
    """Checks that a captured PNG is readable and not solid black/empty.

    File creation alone is insufficient evidence of rendering (software trials can
    produce an all-black capture). Uses Pillow when available and falls back to a
    strict stdlib zlib/struct decoder for 8-bit RGB/RGBA PNGs.
    """
    if not path.is_file() or path.stat().st_size == 0:
        return {"exists": False, "non_blank": False, "reason": "capture missing or empty"}

    try:
        from PIL import Image  # type: ignore
    except ImportError:
        return _inspect_png_stdlib(path)

    try:
        with Image.open(path) as img:
            rgb = img.convert("RGB")
            width, height = rgb.size
            if width <= 0 or height <= 0:
                return {"exists": True, "non_blank": False, "reason": "empty image dimensions"}
            extrema = rgb.getextrema()
            non_black = any(hi > 0 for _, hi in extrema)
            center = rgb.getpixel((width // 2, height // 2))
            return {
                "exists": True,
                "width": width,
                "height": height,
                "center_rgb": list(center),
                "non_blank": non_black,
            }
    except Exception as err:
        return {"exists": True, "non_blank": False, "reason": f"PNG decode failed: {err}"}


def classify_trial_result(
    returncode: int | None,
    timed_out: bool,
    log_text: str,
    capture_info: Mapping[str, Any],
) -> str:
    """Classifies one isolated stock renderer trial truthfully."""
    is_sigtrap = returncode in (-signal.SIGTRAP, 128 + signal.SIGTRAP)
    has_close_missing = "close symbol missing" in log_text
    if is_sigtrap and has_close_missing:
        return "reproduced_cef_sigtrap"
    if is_sigtrap:
        return "trapped_sigtrap"
    if capture_info.get("exists") and capture_info.get("non_blank"):
        return "rendered_non_blank"
    if capture_info.get("exists") and not capture_info.get("non_blank"):
        return "blank_capture"
    if timed_out:
        return "timed_out_without_capture"
    return "exited_without_capture"


def run_isolated_trial(
    renderer: pathlib.Path,
    fixture_dir: pathlib.Path,
    assets_dir: pathlib.Path,
    output_name: str,
    base_env: Mapping[str, str],
    trial_dir: pathlib.Path,
    timeout_secs: float = DEFAULT_TIMEOUT_SECS,
    screenshot_delay: int = DEFAULT_SCREENSHOT_DELAY,
) -> dict[str, Any]:
    trial_dir.mkdir(parents=True, exist_ok=True)
    home = trial_dir / "home"
    config = trial_dir / "config"
    cache = trial_dir / "cache"
    for folder in (home, config, cache):
        folder.mkdir(parents=True, exist_ok=True)

    env = dict(base_env)
    env["HOME"] = str(home)
    env["XDG_CONFIG_HOME"] = str(config)
    env["XDG_CACHE_HOME"] = str(cache)

    capture_path = trial_dir / "capture.png"
    log_path = trial_dir / "renderer.log"
    cmd = [
        str(renderer),
        "--silent",
        "--no-audio-processing",
        "--noautomute",
        "--fps",
        "12",
        "--assets-dir",
        str(assets_dir),
        "--screenshot",
        str(capture_path),
        "--screenshot-delay",
        str(screenshot_delay),
        "--screen-root",
        output_name,
        "--bg",
        str(fixture_dir),
    ]

    def _child_limits() -> None:
        os.setsid()
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
        # Cap file writes at 64 MiB so a looping error cannot fill /tmp.
        resource.setrlimit(resource.RLIMIT_FSIZE, (64 * 1024 * 1024, 64 * 1024 * 1024))

    verified_env = False
    isolation_violated = False
    timed_out = False
    returncode: int | None = None
    with log_path.open("wb") as log_file:
        proc = subprocess.Popen(
            cmd,
            env=env,
            stdout=log_file,
            stderr=subprocess.STDOUT,
            preexec_fn=_child_limits,
        )
        deadline = time.monotonic() + timeout_secs
        try:
            while time.monotonic() < deadline:
                check = _verify_process_tree_environ(proc.pid, env)
                if check is False:
                    isolation_violated = True
                    verified_env = False
                    break
                if check is True:
                    verified_env = True
                polled = proc.poll()
                if polled is not None:
                    returncode = polled
                    break
                if verified_env and capture_path.is_file() and capture_path.stat().st_size > 0:
                    # Wait briefly for capture write to finish, then re-verify tree before accepting.
                    time.sleep(0.25)
                    if _verify_process_tree_environ(proc.pid, env) is False:
                        isolation_violated = True
                        verified_env = False
                    break
                time.sleep(0.05)
            else:
                timed_out = True
        finally:
            # Always tear down the entire process group (even if the leader already trapped),
            # so Chromium/CEF zygote or helper children cannot survive the trial.
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            if proc.poll() is None:
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
            # Give surviving group members a brief grace window before SIGKILL.
            grace_end = time.monotonic() + 0.5
            while time.monotonic() < grace_end:
                try:
                    os.killpg(proc.pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.05)
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            if proc.poll() is None:
                proc.wait(timeout=2.0)
            returncode = proc.returncode if returncode is None else returncode

    log_text = log_path.read_text(encoding="utf-8", errors="replace")
    if isolation_violated or not verified_env:
        reason = (
            "child process violated isolation environment"
            if isolation_violated
            else "child runtime environment was not verified before exit"
        )
        capture_info: dict[str, Any] = {
            "exists": False,
            "non_blank": False,
            "reason": reason,
        }
        outcome = "unverified_isolation"
    else:
        capture_info = inspect_png_non_blank(capture_path)
        outcome = classify_trial_result(returncode, timed_out, log_text, capture_info)
    return {
        "command": cmd,
        "verified_isolation": verified_env and not isolation_violated,
        "returncode": returncode,
        "timed_out": timed_out,
        "close_symbol_missing": "close symbol missing" in log_text,
        "capture": capture_info,
        "outcome": outcome,
        "log_tail": "\n".join(log_text.splitlines()[-25:]),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Static CEF link-order diagnostic and isolated synthetic reproducer for issue #9."
    )
    parser.add_argument(
        "--renderer",
        default=DEFAULT_RENDERER,
        help=f"Renderer path to inspect or run (default: {DEFAULT_RENDERER})",
    )
    parser.add_argument(
        "--gallery-bin",
        default=None,
        help="Path to built wpe-gallery binary for --diagnose-renderer",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--static-only",
        action="store_true",
        help="Read-only ELF diagnostic without executing the renderer (default)",
    )
    mode.add_argument(
        "--isolated-run",
        metavar="HEADLESS_ENV_JSON",
        help="Run unmodified stock renderer against synthetic web and scene fixtures under a private headless Sway + Xwayland environment",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=DEFAULT_TIMEOUT_SECS,
        help=f"Per-trial timeout in seconds (default: {DEFAULT_TIMEOUT_SECS})",
    )
    parser.add_argument(
        "--screenshot-delay",
        type=int,
        default=DEFAULT_SCREENSHOT_DELAY,
        help=f"Renderer --screenshot-delay frames (default: {DEFAULT_SCREENSHOT_DELAY})",
    )
    parser.add_argument(
        "--out",
        default=None,
        help="Optional path to write the JSON report",
    )
    parser.add_argument(
        "--keep-artifacts",
        action="store_true",
        help="Keep synthetic fixture/capture scratch directory after --isolated-run",
    )
    args = parser.parse_args(argv)

    renderer_path = pathlib.Path(args.renderer)
    gallery_bin = find_gallery_binary(args.gallery_bin)
    report: dict[str, Any] = {
        "mode": "isolated_run" if args.isolated_run else "static_only",
        "static_diagnostic": run_static_diagnostic(renderer_path, gallery_bin),
        "safe_guidance": SAFE_GUIDANCE,
        "scope_note": (
            "Synthetic local diagnostic only; does not validate real Steam Workshop "
            "items, NVIDIA/niri sessions, or the live systemd wallpaper unit."
        ),
    }

    if args.isolated_run:
        raw_env = json.loads(pathlib.Path(args.isolated_run).read_text(encoding="utf-8"))
        sanitized_env, output_name = validate_isolated_env(raw_env)
        scratch = pathlib.Path(tempfile.mkdtemp(prefix="wpe-cef-repro-"))
        os.chmod(scratch, 0o700)
        dbus_proc: subprocess.Popen[bytes] | None = None
        try:
            if "DBUS_SESSION_BUS_ADDRESS" not in sanitized_env:
                dbus_proc, dbus_addr = _start_private_dbus(scratch)
                sanitized_env["DBUS_SESSION_BUS_ADDRESS"] = dbus_addr
            fixtures = create_synthetic_fixtures(scratch / "fixtures")
            report["output"] = output_name
            report["trials"] = {
                "web": run_isolated_trial(
                    renderer_path,
                    fixtures["web"],
                    fixtures["assets"],
                    output_name,
                    sanitized_env,
                    scratch / "trial-web",
                    timeout_secs=args.timeout,
                    screenshot_delay=args.screenshot_delay,
                ),
                "scene": run_isolated_trial(
                    renderer_path,
                    fixtures["scene"],
                    fixtures["assets"],
                    output_name,
                    sanitized_env,
                    scratch / "trial-scene",
                    timeout_secs=args.timeout,
                    screenshot_delay=args.screenshot_delay,
                ),
            }
            if args.keep_artifacts:
                report["artifacts_dir"] = str(scratch)
        finally:
            if dbus_proc is not None:
                dbus_proc.terminate()
                try:
                    dbus_proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    dbus_proc.kill()
                    dbus_proc.wait(timeout=3)
            if not args.keep_artifacts:
                shutil.rmtree(scratch, ignore_errors=True)

    rendered = json.dumps(report, indent=2)
    if args.out:
        pathlib.Path(args.out).write_text(rendered + "\n", encoding="utf-8")
    print(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Offline unit tests for tests/cef_startup_repro.py using stubs and synthetic PNGs."""

from __future__ import annotations

import json
import os
import pathlib
import signal
import socket
import struct
import sys
import tempfile
import unittest
import zlib
from unittest import mock

TESTS_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR))
import cef_startup_repro as repro  # noqa: E402


def write_png_rgb(path: pathlib.Path, width: int, height: int, rgb: tuple[int, int, int]) -> None:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    raw = bytearray()
    row = bytes(rgb) * width
    for _ in range(height):
        raw.append(0)  # Filter type None
        raw.extend(row)
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw)))
        + chunk(b"IEND", b"")
    )
    path.write_bytes(png)


class CefStartupReproTests(unittest.TestCase):
    def test_synthetic_fixtures_are_self_contained(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fixtures = repro.create_synthetic_fixtures(pathlib.Path(tmp))
            web_proj = json.loads((fixtures["web"] / "project.json").read_text())
            scene_proj = json.loads((fixtures["scene"] / "project.json").read_text())
            self.assertEqual(web_proj["type"], "web")
            self.assertEqual(web_proj["file"], "index.html")
            self.assertTrue((fixtures["web"] / "index.html").is_file())
            self.assertEqual(scene_proj["type"], "scene")
            self.assertEqual(scene_proj["file"], "scene.json")
            self.assertTrue((fixtures["scene"] / "scene.json").is_file())
            self.assertTrue(fixtures["assets"].is_dir())

    def test_png_inspection_distinguishes_black_from_rendered(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            black = root / "black.png"
            teal = root / "teal.png"
            write_png_rgb(black, 8, 6, (0, 0, 0))
            write_png_rgb(teal, 8, 6, (18, 95, 74))

            black_info = repro.inspect_png_non_blank(black)
            self.assertTrue(black_info["exists"])
            self.assertFalse(black_info["non_blank"])

            teal_info = repro.inspect_png_non_blank(teal)
            self.assertTrue(teal_info["exists"])
            self.assertTrue(teal_info["non_blank"])
            self.assertEqual(teal_info["center_rgb"], [18, 95, 74])

            missing_info = repro.inspect_png_non_blank(root / "missing.png")
            self.assertFalse(missing_info["exists"])
            self.assertFalse(missing_info["non_blank"])

            # Corrupt/truncated PNG must never raise an unhandled exception.
            corrupt = root / "corrupt.png"
            corrupt.write_bytes(b"\x89PNG\r\n\x1a\ntruncated")
            corrupt_info = repro.inspect_png_non_blank(corrupt)
            self.assertTrue(corrupt_info["exists"])
            self.assertFalse(corrupt_info["non_blank"])

    def test_stdlib_png_decoder_handles_rgba_filters_and_corrupt_streams(self) -> None:
        def chunk(tag: bytes, data: bytes) -> bytes:
            crc = zlib.crc32(tag + data) & 0xFFFFFFFF
            return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            # RGBA 4x4 with Sub (1), Up (2), Average (3), and Paeth (4) scanlines -> solid (18, 95, 74, 255)
            w, h = 4, 4
            pixel = bytes((18, 95, 74, 255))
            raw = bytearray()
            # Row 0: filter 1 (Sub): first pixel raw, rest delta 0
            raw.append(1)
            raw.extend(pixel + bytes(4 * (w - 1)))
            # Row 1: filter 2 (Up): identical to prev -> delta 0
            raw.append(2)
            raw.extend(bytes(4 * w))
            # Row 2: filter 3 (Avg): first pixel avg(0, prev) = prev//2, rest avg(left, prev) = pixel -> delta 0
            raw.append(3)
            raw.extend(bytes((p - (p >> 1)) & 0xFF for p in pixel))
            raw.extend(bytes(4 * (w - 1)))
            # Row 3: filter 4 (Paeth): all identical -> predictor == pixel -> delta 0
            raw.append(4)
            raw.extend(bytes(4 * w))

            ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
            rgba_path = root / "filtered-rgba.png"
            rgba_path.write_bytes(
                b"\x89PNG\r\n\x1a\n"
                + chunk(b"IHDR", ihdr)
                + chunk(b"IDAT", zlib.compress(bytes(raw)))
                + chunk(b"IEND", b"")
            )
            info = repro._inspect_png_stdlib(rgba_path)
            self.assertTrue(info["exists"])
            self.assertTrue(info["non_blank"])
            self.assertEqual(info["center_rgb"], [18, 95, 74])

            # Corrupt zlib payload returns non_blank=False cleanly.
            bad_zlib = root / "bad-zlib.png"
            bad_zlib.write_bytes(
                b"\x89PNG\r\n\x1a\n"
                + chunk(b"IHDR", ihdr)
                + chunk(b"IDAT", b"not-zlib")
                + chunk(b"IEND", b"")
            )
            bad_info = repro._inspect_png_stdlib(bad_zlib)
            self.assertTrue(bad_info["exists"])
            self.assertFalse(bad_info["non_blank"])

            # Invalid filter byte returns non_blank=False cleanly.
            bad_flt = root / "bad-filter.png"
            bad_flt.write_bytes(
                b"\x89PNG\r\n\x1a\n"
                + chunk(b"IHDR", ihdr)
                + chunk(b"IDAT", zlib.compress(bytes([9]) + bytes(4 * w) * h))
                + chunk(b"IEND", b"")
            )
            self.assertFalse(repro._inspect_png_stdlib(bad_flt)["non_blank"])

    def test_classify_trial_results(self) -> None:
        self.assertEqual(
            repro.classify_trial_result(
                -signal.SIGTRAP,
                False,
                "close symbol missing\n",
                {"exists": False, "non_blank": False},
            ),
            "reproduced_cef_sigtrap",
        )
        self.assertEqual(
            repro.classify_trial_result(
                133,
                False,
                "close symbol missing\n",
                {"exists": False, "non_blank": False},
            ),
            "reproduced_cef_sigtrap",
        )
        self.assertEqual(
            repro.classify_trial_result(
                0,
                False,
                "",
                {"exists": True, "non_blank": False},
            ),
            "blank_capture",
        )
        self.assertEqual(
            repro.classify_trial_result(
                0,
                False,
                "",
                {"exists": True, "non_blank": True},
            ),
            "rendered_non_blank",
        )

    def test_validate_isolated_env_refuses_unsafe_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            runtime = pathlib.Path(tmp) / "rt"
            runtime.mkdir(mode=0o755)
            # Rejects live user runtime
            with self.assertRaises(ValueError):
                repro.validate_isolated_env({"XDG_RUNTIME_DIR": f"/run/user/{os.getuid()}"})
            # Rejects non-0700 runtime
            with self.assertRaises(ValueError):
                repro.validate_isolated_env({"XDG_RUNTIME_DIR": str(runtime)})
            # Rejects inherited NIRI_SOCKET and LD_PRELOAD
            os.chmod(runtime, 0o700)
            with self.assertRaises(ValueError):
                repro.validate_isolated_env(
                    {"XDG_RUNTIME_DIR": str(runtime), "NIRI_SOCKET": "/tmp/niri"}
                )
            with self.assertRaises(ValueError):
                repro.validate_isolated_env(
                    {"XDG_RUNTIME_DIR": str(runtime), "LD_PRELOAD": "/opt/libcef.so"}
                )
            with self.assertRaises(ValueError):
                repro.validate_isolated_env(
                    {
                        "XDG_RUNTIME_DIR": str(runtime),
                        "DBUS_SESSION_BUS_ADDRESS": f"unix:path=/run/user/{os.getuid()}/bus",
                    }
                )
            # Rejects semicolon-chained D-Bus fallback list
            with self.assertRaises(ValueError):
                repro.validate_isolated_env(
                    {
                        "XDG_RUNTIME_DIR": str(runtime),
                        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={runtime}/bus;unix:path=/run/user/{os.getuid()}/bus",
                    }
                )
            # Rejects absolute / traversal WAYLAND_DISPLAY and live DISPLAY
            wl_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sway_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                wl_sock.bind(str(runtime / "wayland-1"))
                sway_sock.bind(str(runtime / "sway-ipc.sock"))
                with self.assertRaises(ValueError):
                    repro.validate_isolated_env(
                        {
                            "XDG_RUNTIME_DIR": str(runtime),
                            "WAYLAND_DISPLAY": str(runtime / "wayland-1"),
                            "SWAYSOCK": str(runtime / "sway-ipc.sock"),
                            "DISPLAY": ":99",
                        }
                    )
                with self.assertRaises(ValueError):
                    repro.validate_isolated_env(
                        {
                            "XDG_RUNTIME_DIR": str(runtime),
                            "WAYLAND_DISPLAY": "../wayland-1",
                            "SWAYSOCK": str(runtime / "sway-ipc.sock"),
                            "DISPLAY": ":99",
                        }
                    )
                with (
                    mock.patch.dict(os.environ, {"DISPLAY": ":42.0"}),
                    self.assertRaises(ValueError),
                ):
                    repro.validate_isolated_env(
                        {
                            "XDG_RUNTIME_DIR": str(runtime),
                            "WAYLAND_DISPLAY": "wayland-1",
                            "SWAYSOCK": str(runtime / "sway-ipc.sock"),
                            "DISPLAY": ":42",
                        }
                    )
                # Empty DBUS_SESSION_BUS_ADDRESS is stripped from sanitized env rather than blocking private dbus startup.
                with (
                    mock.patch.object(pathlib.Path, "is_socket", return_value=True),
                    mock.patch(
                        "subprocess.check_output",
                        return_value=json.dumps([{"name": "HEADLESS-1"}]),
                    ),
                ):
                    sanitized, out_name = repro.validate_isolated_env(
                        {
                            "XDG_RUNTIME_DIR": str(runtime),
                            "WAYLAND_DISPLAY": "wayland-1",
                            "SWAYSOCK": str(runtime / "sway-ipc.sock"),
                            "DISPLAY": ":99",
                            "DBUS_SESSION_BUS_ADDRESS": "",
                        }
                    )
                    self.assertEqual(out_name, "HEADLESS-1")
                    self.assertNotIn("DBUS_SESSION_BUS_ADDRESS", sanitized)
            finally:
                wl_sock.close()
                sway_sock.close()

    def test_isolated_trial_with_stub_renderers_verifies_environ_and_outcomes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            runtime = root / "rt"
            runtime.mkdir(mode=0o700)

            # Create dummy Unix sockets inside private runtime to simulate isolated env.
            wl_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sway_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                wl_sock.bind(str(runtime / "wayland-1"))
                sway_sock.bind(str(runtime / "sway-ipc.sock"))
                fixtures = repro.create_synthetic_fixtures(root / "fixtures")

                base_env = {
                    "PATH": "/usr/bin:/bin",
                    "LANG": "C.UTF-8",
                    "XDG_RUNTIME_DIR": str(runtime),
                    "WAYLAND_DISPLAY": "wayland-1",
                    "SWAYSOCK": str(runtime / "sway-ipc.sock"),
                    "DISPLAY": ":99",
                    "XDG_SESSION_TYPE": "wayland",
                    "ALSA_CONFIG_PATH": "/dev/null",
                    "SDL_AUDIODRIVER": "dummy",
                    "PULSE_SERVER": f"unix:{runtime / 'no-pulse'}",
                }

                # Stub 1: reproduces CEF SIGTRAP after spawning a helper child, verifying
                # both isolation check and full process-group cleanup after leader traps.
                child_pid_file = root / "helper.pid"
                trap_stub = root / "stub-trap.sh"
                trap_stub.write_text(
                    "#!/bin/sh\n"
                    f"sleep 60 & echo $! > \"{child_pid_file}\"\n"
                    "sleep 0.15\n"
                    "echo 'close symbol missing' >&2\n"
                    "kill -TRAP $$\n",
                    encoding="utf-8",
                )
                trap_stub.chmod(0o755)
                web_res = repro.run_isolated_trial(
                    trap_stub,
                    fixtures["web"],
                    fixtures["assets"],
                    "HEADLESS-1",
                    base_env,
                    root / "trial-web",
                    timeout_secs=3.0,
                )
                self.assertTrue(web_res["verified_isolation"])
                self.assertTrue(web_res["close_symbol_missing"])
                self.assertEqual(web_res["outcome"], "reproduced_cef_sigtrap")
                helper_pid = int(child_pid_file.read_text(encoding="utf-8").strip())
                with self.assertRaises(ProcessLookupError):
                    os.kill(helper_pid, 0)

                # Stub 1b: child injecting LD_PRELOAD must fail isolation verification.
                bad_env_stub = root / "stub-bad-env.sh"
                bad_env_stub.write_text(
                    "#!/bin/sh\nLD_PRELOAD=/nonexistent.so sleep 0.3\necho 'close symbol missing' >&2\nkill -TRAP $$\n",
                    encoding="utf-8",
                )
                bad_env_stub.chmod(0o755)
                bad_res = repro.run_isolated_trial(
                    bad_env_stub,
                    fixtures["web"],
                    fixtures["assets"],
                    "HEADLESS-1",
                    base_env,
                    root / "trial-bad-env",
                    timeout_secs=3.0,
                )
                self.assertFalse(bad_res["verified_isolation"])
                self.assertEqual(bad_res["outcome"], "unverified_isolation")

                # Stub 2: writes a non-blank synthetic purple PNG for scene baseline.
                ok_stub = root / "stub-scene.py"
                ok_stub.write_text(
                    f"""#!{sys.executable}
import pathlib, struct, sys, time, zlib
out = pathlib.Path(sys.argv[sys.argv.index("--screenshot") + 1])
time.sleep(0.15)
def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
raw = b"".join(b"\\x00" + bytes((102, 51, 178)) * 8 for _ in range(6))
ihdr = struct.pack(">IIBBBBB", 8, 6, 8, 2, 0, 0, 0)
out.write_bytes(b"\\x89PNG\\r\\n\\x1a\\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
time.sleep(1.0)
""",
                    encoding="utf-8",
                )
                ok_stub.chmod(0o755)
                scene_res = repro.run_isolated_trial(
                    ok_stub,
                    fixtures["scene"],
                    fixtures["assets"],
                    "HEADLESS-1",
                    base_env,
                    root / "trial-scene",
                    timeout_secs=3.0,
                )
                self.assertTrue(scene_res["verified_isolation"])
                self.assertEqual(scene_res["outcome"], "rendered_non_blank")
                self.assertEqual(scene_res["capture"]["center_rgb"], [102, 51, 178])
            finally:
                wl_sock.close()
                sway_sock.close()

    def test_validate_isolated_env_rejects_non_headless_output(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            runtime = pathlib.Path(tmp) / "rt"
            runtime.mkdir(mode=0o700)
            wl_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sway_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                wl_sock.bind(str(runtime / "wayland-1"))
                sway_sock.bind(str(runtime / "sway-ipc.sock"))
                with (
                    mock.patch.object(pathlib.Path, "is_socket", return_value=True),
                    mock.patch(
                        "subprocess.check_output",
                        return_value=json.dumps([{"name": "DP-1"}]),
                    ),
                ):
                    with self.assertRaises(ValueError):
                        repro.validate_isolated_env(
                            {
                                "XDG_RUNTIME_DIR": str(runtime),
                                "WAYLAND_DISPLAY": "wayland-1",
                                "SWAYSOCK": str(runtime / "sway-ipc.sock"),
                                "DISPLAY": ":99",
                            }
                        )
            finally:
                wl_sock.close()
                sway_sock.close()


if __name__ == "__main__":
    unittest.main()

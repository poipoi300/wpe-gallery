"""X11 clone, span, hotplug and display-profile regression for the renderer service.

Run ONLY inside an agent-owned headless sway with Xwayland: a private
XDG_RUNTIME_DIR, HOME and XDG_CONFIG_HOME, a private session D-Bus,
XDG_SESSION_TYPE=x11, DISPLAY naming that sway's Xwayland, WAYLAND_DISPLAY
unset, and SWAY_WAYLAND_DISPLAY naming sway's socket (used only to start a
rootful Xwayland). HOME must link the Wallpaper Engine assets at
.local/share/Steam/steamapps/common/wallpaper_engine.

    python3 tests/x11_displays.py TARGET_DIR

TARGET_DIR holds debug/wpe-gallery, debug/wpe-gallery-launch and
debug/examples/display_apply. Starts the real /usr/bin/linux-wallpaperengine
under the real launcher with synthetic video fixtures, software GL and no audio
devices; systemctl is mocked to send the launcher SIGHUP.
"""
import ctypes, json, os, pathlib, signal, subprocess, sys, tempfile, time

from PIL import Image

target = pathlib.Path(sys.argv[1]).resolve() / "debug"
env = dict(os.environ)
runtime = pathlib.Path(env["XDG_RUNTIME_DIR"]).resolve()
home = pathlib.Path(env["HOME"]).resolve()
config = pathlib.Path(env["XDG_CONFIG_HOME"]).resolve()
assert runtime != pathlib.Path(f"/run/user/{os.getuid()}") and runtime.stat().st_mode & 0o777 == 0o700
assert home != pathlib.Path(__import__("pwd").getpwuid(os.getuid()).pw_dir).resolve(), "Private HOME required"
assert pathlib.Path(env["SWAYSOCK"]).resolve().parent == runtime
# Fixtures, whitelist, assignments and profiles are written here: never a real profile.
assert config.is_relative_to(home), "XDG_CONFIG_HOME must be inside the private HOME"
assert env.get("XDG_SESSION_TYPE") == "x11" and "WAYLAND_DISPLAY" not in env and "NIRI_SOCKET" not in env
assert env.get("DBUS_SESSION_BUS_ADDRESS"), "Private session bus required"
assert (home / ".local/share/Steam/steamapps/common/wallpaper_engine/assets").is_dir()


def sway(*args):
    subprocess.run(["swaymsg", *args], env=env, check=True, stdout=subprocess.DEVNULL)


def outputs():
    return json.loads(subprocess.check_output([str(target / "examples/display_apply"), "outputs"], env=env))


assert all(o["name"].startswith("HEADLESS-") for o in json.loads(subprocess.check_output(["swaymsg", "-t", "get_outputs"], env=env)))
sway("create_output")
sway("output", "HEADLESS-1", "mode", "640x360", "position", "0", "0")
sway("output", "HEADLESS-2", "mode", "640x360", "position", "640", "0")
time.sleep(.5)
# DISPLAY must be this sway's Xwayland: /tmp/.X11-unix is shared with real sessions.
assert [o["name"] for o in outputs()] == ["HEADLESS-1", "HEADLESS-2"], outputs()

artifact = pathlib.Path(tempfile.mkdtemp(prefix="wpe-x11-", dir=home))
library = home / ".local/share/Steam/steamapps/workshop/content/431960"
library.mkdir(parents=True, exist_ok=True)
assert library.resolve().is_relative_to(home), "Link only the assets folder, not the real Steam library"
PROBE = "TST Probe A SN1"  # HEADLESS-1's identity once the test gives it an EDID
RED, GREEN, BLUE, BLACK = (219, 52, 28), (18, 180, 66), (32, 64, 208), (0, 0, 0)
fixtures = {
    # Left half red, right half green: clone repeats it per output, span splits it.
    "2001": ["-f", "lavfi", "-i", "color=c=0xDB341D:s=320x180:d=4,format=yuv420p[l];color=c=0x13B442:s=320x180:d=4[r];[l][r]hstack"],
    "2002": ["-f", "lavfi", "-i", "color=c=0x2040D0:s=640x180:d=4"],
}
reviews = {}
for id in ["2001", "2002", "2003"]:
    item = library / id
    item.mkdir(exist_ok=True)
    if id in fixtures:
        subprocess.run(["ffmpeg", "-loglevel", "error", *fixtures[id], "-c:v", "libx264", "-pix_fmt", "yuv420p", "-r", "30", str(item / "v.mp4")], check=True)
    else:
        # Reviewed safe and hash-matching, but not a video: the renderer paints black.
        (item / "v.mp4").write_bytes(bytes(range(256)) * 12)
    (item / "project.json").write_text(json.dumps({"type": "video", "file": "v.mp4", "title": f"Synthetic {id}"}))
    digest = subprocess.check_output([str(target / "wpe-gallery"), "--content-hash", str(item)], text=True).strip()
    reviews[id] = dict(verdict="safe", reviewed="2026-12-17", reviewer="Automated synthetic fixture", notes="Not a real wallpaper review", content_hash=digest)
(config / "wpe-gallery").mkdir(parents=True, exist_ok=True)
(config / "wpe-gallery/whitelist.json").write_text(json.dumps(reviews))
assignments = config / "linux-wallpaperengine/assignments.json"
assignments.parent.mkdir(parents=True, exist_ok=True)
mock = artifact / "bin"
mock.mkdir()
(mock / "systemctl").write_text(f"#!/bin/sh\necho \"$*\" >> {artifact}/systemctl.log\nkill -HUP \"$(cat {artifact}/launcher.pid)\"\n")
(mock / "systemctl").chmod(0o755)
env.update(
    PATH=f"{mock}:{env['PATH']}", WPE_FPS="2",
    LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe",
    SDL_AUDIODRIVER="dummy", ALSA_CONFIG_PATH="/dev/null",
    PULSE_SERVER="unix:/nonexistent", PIPEWIRE_REMOTE="/nonexistent",
    # Software video decoding: no CUDA, VDPAU or VA-API device.
    CUDA_VISIBLE_DEVICES="", VDPAU_DRIVER="none", LIBVA_DRIVER_NAME="none",
)

x = ctypes.CDLL("libX11.so.6")
x.XOpenDisplay.restype = ctypes.c_void_p
x.XOpenDisplay.argtypes = [ctypes.c_char_p]
x.XCloseDisplay.argtypes = [ctypes.c_void_p]
x.XDefaultRootWindow.restype = ctypes.c_ulong
x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
x.XInternAtom.restype = ctypes.c_ulong
x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XGetWindowProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_long, ctypes.c_long, ctypes.c_int, ctypes.c_ulong,
    ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_void_p)]
x.XGetGeometry.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_ulong)] + [ctypes.POINTER(ctypes.c_int)] * 2 + [ctypes.POINTER(ctypes.c_uint)] * 4
x.XGetImage.restype = ctypes.c_void_p
x.XGetImage.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_int]
# Renderers rewrite _XROOTPMAP_ID each frame, so it can briefly name a pixmap
# whose renderer was just replaced: ignore X errors (Xlib's default exits).
x_errors = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)(lambda display, event: 0)
x.XSetErrorHandler(x_errors)


class XImage(ctypes.Structure):
    _fields_ = [("width", ctypes.c_int), ("height", ctypes.c_int), ("xoffset", ctypes.c_int), ("format", ctypes.c_int), ("data", ctypes.c_void_p),
                ("byte_order", ctypes.c_int), ("bitmap_unit", ctypes.c_int), ("bitmap_bit_order", ctypes.c_int), ("bitmap_pad", ctypes.c_int),
                ("depth", ctypes.c_int), ("bytes_per_line", ctypes.c_int), ("bits_per_pixel", ctypes.c_int)]


def root_pixmap(d):
    """The pixmap a renderer last named in _XROOTPMAP_ID, or None."""
    root = x.XDefaultRootWindow(d)
    atom = x.XInternAtom(d, b"_XROOTPMAP_ID", 1)
    t, f, n, after, data = ctypes.c_ulong(), ctypes.c_int(), ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_void_p()
    if not atom or x.XGetWindowProperty(d, root, atom, 0, 1, 0, 0, *map(ctypes.byref, (t, f, n, after, data))) != 0 or n.value != 1:
        return None
    return ctypes.cast(data, ctypes.POINTER(ctypes.c_ulong))[0]


xr = ctypes.CDLL("libXrandr.so.2")


class ScreenResources(ctypes.Structure):
    _fields_ = [("timestamp", ctypes.c_ulong), ("config_timestamp", ctypes.c_ulong), ("ncrtc", ctypes.c_int), ("crtcs", ctypes.POINTER(ctypes.c_ulong)),
                ("noutput", ctypes.c_int), ("outputs", ctypes.POINTER(ctypes.c_ulong))]


class OutputInfo(ctypes.Structure):
    _fields_ = [("timestamp", ctypes.c_ulong), ("crtc", ctypes.c_ulong), ("name", ctypes.c_char_p)]


xr.XRRGetScreenResourcesCurrent.restype = ctypes.POINTER(ScreenResources)
xr.XRRGetScreenResourcesCurrent.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
xr.XRRGetOutputInfo.restype = ctypes.POINTER(OutputInfo)
xr.XRRGetOutputInfo.argtypes = [ctypes.c_void_p, ctypes.POINTER(ScreenResources), ctypes.c_ulong]
xr.XRRChangeOutputProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
xr.XRRFreeOutputInfo.argtypes = [ctypes.c_void_p]
xr.XRRFreeScreenResources.argtypes = [ctypes.c_void_p]
x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]


def set_edid(output, vendor, model, serial):
    """Gives a RandR output the EDID a monitor would report (headless outputs have none)."""
    edid = bytearray(128)
    edid[:8] = b"\0\xff\xff\xff\xff\xff\xff\0"
    edid[8:10] = sum((ord(c) - 64) << shift for c, shift in zip(vendor, (10, 5, 0))).to_bytes(2, "big")
    edid[54:72] = bytes([0, 0, 0, 0xFC, 0]) + f"{model}\n".encode().ljust(13, b" ")
    edid[72:90] = bytes([0, 0, 0, 0xFF, 0]) + f"{serial}\n".encode().ljust(13, b" ")
    d = x.XOpenDisplay(env["DISPLAY"].encode())
    assert d
    try:
        resources = xr.XRRGetScreenResourcesCurrent(d, x.XDefaultRootWindow(d))
        ids = [resources.contents.outputs[i] for i in range(resources.contents.noutput)]
        for id in ids:
            info = xr.XRRGetOutputInfo(d, resources, id)
            name = info.contents.name
            xr.XRRFreeOutputInfo(info)
            if name == output.encode():
                xr.XRRChangeOutputProperty(d, id, x.XInternAtom(d, b"EDID", 0), x.XInternAtom(d, b"INTEGER", 0), 8, 0, bytes(edid), len(edid))
                break
        else:
            raise AssertionError(f"{output} not in RandR")
        xr.XRRFreeScreenResources(resources)
        x.XSync(d, 0)
    finally:
        x.XCloseDisplay(d)


def property_pixmap(display):
    d = x.XOpenDisplay(display.encode())
    assert d, display
    try:
        return root_pixmap(d)
    finally:
        x.XCloseDisplay(d)


def kill_after_takeover(display, before, process_ids):
    """SIGKILLs the replacement renderer once it has taken over the root."""
    deadline = time.monotonic() + 20
    while property_pixmap(display) in (before, None):
        assert time.monotonic() < deadline, "replacement never painted"
        time.sleep(.05)
    for pid in process_ids():
        os.kill(pid, signal.SIGKILL)


def capture(display, root_window=False):
    """The renderer's root pixmap (rootless) or the displayed root window (rootful)."""
    d = x.XOpenDisplay(display.encode())
    assert d, display
    try:
        drawable = x.XDefaultRootWindow(d)
        if not root_window:
            drawable = root_pixmap(d)
            if not drawable:
                return None
        r, xi, yi = ctypes.c_ulong(), ctypes.c_int(), ctypes.c_int()
        w, h, bw, depth = (ctypes.c_uint() for _ in range(4))
        if not x.XGetGeometry(d, drawable, *map(ctypes.byref, (r, xi, yi, w, h, bw, depth))):
            return None
        image = x.XGetImage(d, drawable, 0, 0, w.value, h.value, 0xFFFFFFFF, 2)
        if not image:
            return None
        im = XImage.from_address(image)
        raw = ctypes.string_at(im.data, im.bytes_per_line * im.height)
        return Image.frombuffer("RGB", (im.width, im.height), raw, "raw", "BGRX", im.bytes_per_line, 1)
    finally:
        x.XCloseDisplay(d)


def near(a, b):
    return all(abs(p - q) <= 6 for p, q in zip(a, b))


def expect_root(name, colors, display=None, root_window=False, timeout=20):
    """Waits until the samples at y=180 for x=160, 480, 800, 1120 match."""
    deadline = time.monotonic() + timeout
    while True:
        image = capture(display or env["DISPLAY"], root_window)
        if image is None:
            assert time.monotonic() < deadline, f"{name}: no readable root"
            time.sleep(.1)
            continue
        got = [image.getpixel((sx, 180)) for sx in (160, 480, 800, 1120)[:len(colors)]]
        if all(near(g, c) for g, c in zip(got, colors)):
            image.save(artifact / f"{name}.png")
            print(f"PASS: {name} {got}")
            return image
        if time.monotonic() > deadline:
            image.save(artifact / f"{name}-FAILED.png")
            raise AssertionError(f"{name}: root shows {got}, expected {colors}")
        time.sleep(.25)


def status():
    try:
        return json.loads((runtime / "wpe-gallery/supervisor.json").read_text())
    except (FileNotFoundError, json.JSONDecodeError):
        return None


def wait_status(predicate, what, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        current = status()
        if current and predicate(current):
            return current
        time.sleep(.1)
    raise AssertionError(f"timed out waiting for {what}: {status()}")


def presented(current):
    return sorted({**current["presented"].get("outputs", {}), **current["presented"].get("displays", {})})


def apply(*args, expect_ok=True):
    started = time.monotonic()
    result = subprocess.run([str(target / "examples/display_apply"), *args], env=env, capture_output=True, text=True)
    elapsed = time.monotonic() - started
    out = (result.stdout + result.stderr).strip()
    assert (result.returncode == 0) == expect_ok, f"{args}: {out}"
    if expect_ok:
        # Promotion must come from the renderer's readiness screenshot, not the 15 s timeout.
        assert elapsed < 12, f"{args} took {elapsed:.1f}s"
    print(f"{'PASS' if expect_ok else 'PASS (refused)'}: {' '.join(args)} -> {out.splitlines()[-1] if out else ''} ({elapsed:.1f}s)")
    return out


def config():
    return json.loads(assignments.read_text())


launchers = []


def start_launcher(extra=None):
    log = open(artifact / f"launcher-{len(launchers)}.log", "w")
    launcher = subprocess.Popen([str(target / "wpe-gallery-launch")], env={**env, **(extra or {})}, stdout=log, stderr=subprocess.STDOUT,
                                preexec_fn=lambda: __import__("resource").setrlimit(__import__("resource").RLIMIT_FSIZE, (1 << 30, 1 << 30)))
    (artifact / "launcher.pid").write_text(str(launcher.pid))
    launchers.append(launcher)
    return launcher


def stop(process):
    process.send_signal(signal.SIGTERM)
    try:
        process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()


rootful = None
try:
    assignments.write_text(json.dumps({"version": 1, "outputs": {"HEADLESS-1": {"wallpaper_id": "2002", "properties": {}}}}))
    start_launcher()
    wait_status(lambda s: s["state"] == "presenting", "first renderer")
    expect_root("independent-start", [BLUE])

    # A display with an EDID is keyed by its identity, not its connector.
    set_edid("HEADLESS-1", "TST", "Probe A", "SN1")
    assert outputs()[0]["identity"] == PROBE, outputs()
    apply("apply", "HEADLESS-1", "2002", "independent")
    assert config()["displays"][PROBE]["wallpaper_id"] == "2002", config()
    print("PASS: EDID identity read from RandR keys the Apply")

    apply("apply", "HEADLESS-1", "2001", "clone")
    expect_root("clone", [RED, GREEN, RED, GREEN])
    assert config()["group"]["mode"] == "clone"

    apply("apply", "HEADLESS-1", "2001", "span")
    expect_root("span", [RED, RED, GREEN, GREEN])
    subprocess.run([str(target / "examples/display_apply"), "save-profile", "spanned"], env=env, check=True)

    apply("apply", "HEADLESS-2", "2002", "independent")
    expect_root("independent-both", [BLUE, BLUE, BLUE, BLUE])
    assert "group" not in config()

    # Hotplug while idle: the renderer cannot follow RandR, so the service restarts it.
    generation = status()["generation"]
    sway("output", "HEADLESS-2", "disable")
    wait_status(lambda s: s["generation"] > generation and s["state"] == "presenting" and presented(s) == [PROBE], "restart without HEADLESS-2")
    assert expect_root("unplugged", [BLUE]).size == (640, 360)
    generation = status()["generation"]
    sway("output", "HEADLESS-2", "enable")
    wait_status(lambda s: s["generation"] > generation and s["state"] == "presenting" and presented(s) == ["HEADLESS-2", PROBE], "restart with HEADLESS-2")
    expect_root("hotplug-restored", [BLUE, BLUE, BLUE, BLUE])

    apply("restore-profile", "spanned")
    expect_root("profile-restored", [RED, RED, GREEN, GREEN])

    # A member disconnects: the saved span stays the intent and returns with the display.
    generation = status()["generation"]
    sway("output", "HEADLESS-2", "disable")
    wait_status(lambda s: s["generation"] > generation and s["state"] == "presenting" and s["presented"].get("group") is None, "independent fallback")
    expect_root("member-gone", [BLUE])
    assert config()["group"]["mode"] == "span"
    generation = status()["generation"]
    sway("output", "HEADLESS-2", "enable")
    wait_status(lambda s: s["generation"] > generation and s["state"] == "presenting" and (s["presented"].get("group") or {}).get("mode") == "span", "span on reconnect")
    expect_root("span-on-reconnect", [RED, RED, GREEN, GREEN])

    # Reconnect between listing and Apply: a new RandR output is not the selected one.
    before = assignments.read_text()
    go = artifact / "go"
    pending = subprocess.Popen([str(target / "examples/display_apply"), "apply", "HEADLESS-2", "2002", "independent", str(go)], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    assert pending.stdout.readline().strip() == "listed"
    generation = status()["generation"]
    sway("output", "HEADLESS-2", "disable")
    sway("output", "HEADLESS-2", "enable")
    wait_status(lambda s: s["generation"] >= generation + 1 and s["state"] == "presenting" and (s["presented"].get("group") or {}).get("mode") == "span", "span after replug")
    go.touch()
    out = pending.communicate(timeout=30)[0]
    assert pending.returncode != 0 and "disconnected or changed" in out, out
    assert assignments.read_text() == before
    print("PASS: reconnect between listing and Apply refused; assignments unchanged")

    # Reconnect while the replacement renderer starts: refused before promotion.
    launcher = launchers[-1].pid
    children = lambda: {int(p) for p in pathlib.Path(f"/proc/{launcher}/task/{launcher}/children").read_text().split()}
    current = children()
    racing = subprocess.Popen([str(target / "examples/display_apply"), "apply", "HEADLESS-1", "2001", "clone"], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    deadline = time.monotonic() + 20
    while not children() - current:
        assert time.monotonic() < deadline and racing.poll() is None, "replacement renderer never started"
        time.sleep(.02)
    assert status()["state"] == "starting", status()
    sway("output", "HEADLESS-2", "disable")
    sway("output", "HEADLESS-2", "enable")
    out = racing.communicate(timeout=60)[0]
    assert racing.returncode != 0 and "disconnected or changed" in out and "still running" in out, out
    assert assignments.read_text() == before
    print(f"PASS: reconnect during renderer start refused: {out.strip().splitlines()[-1]}")
    wait_status(lambda s: s["state"] == "presenting" and (s["presented"].get("group") or {}).get("mode") == "span", "span after the refused Apply")
    expect_root("span-kept", [RED, RED, GREEN, GREEN])
    stop(launchers[-1])
    log = "".join(p.read_text() for p in artifact.glob("launcher-*.log"))
    assert "not ready after" not in log, "a renderer was promoted by timeout"
    assert "Using hardware decoding" not in log, "video decoding reached a GPU"

    # A failed replacement must not leave the root on its dead pixmap. Rootful
    # Xwayland shows the root window, so GetImage sees what a user would.
    read, write = os.pipe()
    rootful = subprocess.Popen(["Xwayland", "-geometry", "640x360", "-shm", "-noreset", "-displayfd", str(write)], pass_fds=[write],
                               env={**env, "WAYLAND_DISPLAY": env["SWAY_WAYLAND_DISPLAY"]}, stdout=subprocess.DEVNULL, stderr=open(artifact / "rootful.log", "w"))
    os.close(write)
    number = b""
    while not number.endswith(b"\n"):
        number += os.read(read, 16)
    display = f":{number.decode().strip()}"
    env["DISPLAY"] = display
    name = outputs()[0]["name"]

    # Control: the renderer alone leaves the dead replacement's pixmap on the root.
    renderer = lambda id: subprocess.Popen(["/usr/bin/linux-wallpaperengine", "--silent", "--fps", "2", "--screen-root", name, "--bg", str(library / id), "--scaling", "fill"],
                                           env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    shown = renderer("2002")
    expect_root("control-shown", [BLUE], display, root_window=True)
    before = property_pixmap(display)
    replacement = renderer("2001")
    kill_after_takeover(display, before, lambda: [replacement.pid])
    replacement.wait()
    time.sleep(1.5)
    assert shown.poll() is None
    expect_root("control-dead-pixmap", [BLACK], display, root_window=True, timeout=1)
    stop(shown)

    assignments.write_text(json.dumps({"version": 1, "outputs": {name: {"wallpaper_id": "2002", "properties": {}}}}))
    start_launcher()
    wait_status(lambda s: s["state"] == "presenting" and presented(s) == [name], "rootful renderer")
    expect_root("rootful-shown", [BLUE], display, root_window=True)
    launcher = launchers[-1].pid
    children = lambda: {int(p) for p in pathlib.Path(f"/proc/{launcher}/task/{launcher}/children").read_text().split()}
    current, before = children(), property_pixmap(display)
    failing = subprocess.Popen([str(target / "examples/display_apply"), "apply", name, "2001", "independent"], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    kill_after_takeover(display, before, lambda: children() - current)
    out = failing.communicate(timeout=30)[0]
    assert failing.returncode != 0 and "before presenting" in out, out
    print(f"PASS (refused): replacement killed after taking the root: {out.strip().splitlines()[-1]}")
    expect_root("previous-wallpaper-shown-again", [BLUE], display, root_window=True, timeout=5)

    assert "cannot show the previous wallpaper again" not in (artifact / f"launcher-{len(launchers) - 1}.log").read_text()
    assert "Using hardware decoding" not in "".join(p.read_text() for p in artifact.glob("launcher-*.log"))
    print("PASS: X11 clone, span, hotplug, reconnect validation, profiles and failed-replacement repaint")
    print("Evidence:", artifact)
finally:
    for launcher in launchers:
        if launcher.poll() is None:
            stop(launcher)
    if rootful:
        rootful.terminate()
        rootful.wait()

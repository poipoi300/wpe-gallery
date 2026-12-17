"""Pointer regression. Run ONLY against an existing agent-owned headless sway.
Usage: python3 tests/gui_pointer.py /path/to/private/headless-env.json [binary]
Builds a virtual pointer locally; installs nothing. Never starts a renderer/unit.
"""
import json, os, pathlib, shutil, subprocess, sys, tempfile, time

from PIL import Image, ImageChops

repo = pathlib.Path(__file__).resolve().parents[1]
env = json.loads(pathlib.Path(sys.argv[1]).read_text())
binary = pathlib.Path(sys.argv[2] if len(sys.argv) > 2 else repo / "target/release/wpe-gallery").resolve()
assert env.get("WAYLAND_DISPLAY") and env.get("SWAYSOCK"), "Explicit isolated compositor environment required"
runtime=pathlib.Path(env["XDG_RUNTIME_DIR"]).resolve()
assert runtime != pathlib.Path(f"/run/user/{os.getuid()}"), "Private runtime required"
assert runtime.stat().st_mode & 0o777 == 0o700
assert pathlib.Path(env["SWAYSOCK"]).parent.resolve() == runtime
assert (runtime / env["WAYLAND_DISPLAY"]).is_socket()
outputs = json.loads(subprocess.check_output(["swaymsg", "-t", "get_outputs"], env=env))
assert outputs and all(o["name"].startswith("HEADLESS-") for o in outputs), "Refusing a non-headless compositor"
out = next(o for o in outputs if o["name"] == "HEADLESS-1")
assert out["current_mode"]["width"] == 5120 and out["scale"] == 1.25
artifact = pathlib.Path(tempfile.mkdtemp(prefix="wpe-pointer-"))
home = artifact / "home"; config = artifact / "config"
root = home / ".local/share/Steam/steamapps/workshop/content/431960"
square_png = Image.new("RGB", (32, 32), (34, 85, 136))
reviews = {}
for id, title, verdict in [("1001", "A safe fixture", "safe"),
        ("1002", "B safe fixture with a very long title that must stay in its own tile", "safe"),
        ("1003", "C blocked fixture", "blocked"), ("1004", "D unreviewed fixture", None),
        ("1005", "E changed fixture", "safe")]:
    p = root / id; p.mkdir(parents=True)
    (p / "project.json").write_text(json.dumps({"title": title, "type": "scene", "file": "scene.json", "preview": "preview.png", "description": "Synthetic regression fixture", "tags": ["Test"]}))
    square_png.save(p / "preview.png")
    if verdict:
        digest = subprocess.check_output([str(binary), "--content-hash", str(p)], text=True).strip()
        reviews[id] = dict(verdict=verdict, reviewed="2026-11-16", reviewer="Automated synthetic fixture", notes="Not a real wallpaper review", content_hash=digest)
(root / "1005/changed.txt").write_text("Changed after synthetic review")
(config / "wpe-gallery").mkdir(parents=True)
(config / "wpe-gallery/whitelist.json").write_text(json.dumps(reviews))
mock = artifact / "bin"; mock.mkdir()
runtime_state = runtime / "wpe-gallery"
assert not (runtime_state / "supervisor.json").exists(), "Use a fresh test runtime"
(mock / "systemctl").write_text(f"""#!/usr/bin/python3
import json, os, pathlib, sys
with open({str(artifact / "systemctl.log")!r}, "a") as log:
    print(" ".join(sys.argv[1:]), file=log)
runtime = pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / "wpe-gallery"
request = json.loads((runtime / "request.json").read_text())
assignments = request["expected"]["assignments"]
config = pathlib.Path(os.environ["XDG_CONFIG_HOME"]) / "linux-wallpaperengine/assignments.json"
config.write_text(json.dumps(assignments))
status = runtime / "supervisor.tmp"
status.write_text(json.dumps(dict(
    process=request["expected"]["owner"], generation=1, request_id=request["id"],
    state="presenting", presented=assignments,
)))
status.replace(runtime / "supervisor.json")
""")
(mock / "systemctl").chmod(0o755)
env.update(HOME=str(home), XDG_CONFIG_HOME=str(config), PATH=str(mock)+":"+env["PATH"], PULSE_SINK="wpe-tests-no-real-audio")
env.pop("NIRI_SOCKET", None); env.pop("DISPLAY", None)
protocol = repo / "tests/wayland/pointer.xml"
for mode, dest in [("client-header", "pointer.h"), ("private-code", "pointer.c")]:
    subprocess.run(["wayland-scanner", mode, str(protocol), str(artifact / dest)], check=True)
flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "wayland-client"], text=True).split()
subprocess.run(["clang", "-I"+str(artifact), str(repo / "tests/wayland/pointer-device.c"), str(artifact / "pointer.c"), "-o", str(artifact / "pointer-device"), *flags], check=True)
pointer = subprocess.Popen([str(artifact / "pointer-device")], env=env, stdout=subprocess.PIPE, text=True)
assert pointer.stdout.readline().strip() == "ready"
app = subprocess.Popen([str(binary)], env=env, stdout=open(artifact / "app.log", "w"), stderr=subprocess.STDOUT)
# /proc/PID/environ is the parent's until exec completes.
for _ in range(100):
    if os.readlink(f"/proc/{app.pid}/exe") == str(binary): break
    time.sleep(.02)
data=pathlib.Path(f"/proc/{app.pid}/environ").read_bytes().split(b"\0")
for key in ["XDG_RUNTIME_DIR","WAYLAND_DISPLAY"]:
    assert (key+"="+env[key]).encode() in data
def ipc(*args):
    subprocess.run(["swaymsg", *args], env=env, check=True, stdout=subprocess.DEVNULL)
def click(x, y, hold=.15):
    ipc("seat", "-", "cursor", "set", str(x), str(y))
    ipc("seat", "-", "cursor", "press", "button1"); time.sleep(hold)
    ipc("seat", "-", "cursor", "release", "button1"); time.sleep(.3)
# Apply is pinned to the bottom of the details pane (1152 logical px tall).
APPLY_Y = 1110
def capture(name):
    subprocess.run(["grim", "-o", "HEADLESS-1", str(artifact / name)], env=env, check=True)
try:
    time.sleep(2)
    ipc('[app_id="io.github.poipoi300.wpe-gallery"]', "focus")
    capture("default-safe-only.png")
    # The square fixture must cover the entire landscape tile, including its right edge.
    with Image.open(artifact / "default-safe-only.png") as screen:
        for x in (50, 300, 360, 605):
            assert screen.getpixel((int(x * out["scale"]), int(110 * out["scale"])))[:3] == (34, 85, 136)
    # Image click and held press across redraws.
    click(400, 150, .4)
    capture("selected-by-pointer.png")
    click(3900, APPLY_Y)
    assignment = config / "linux-wallpaperengine/assignments.json"
    assert json.loads(assignment.read_text())["outputs"]["HEADLESS-1"]["wallpaper_id"] == "1002"
    assert (artifact / "systemctl.log").read_text().strip() == "--user reload-or-restart linux-wallpaperengine.service"
    capture("assigned.png")
    # The selection stays on item B while Apply adds its target-display badge.
    with Image.open(artifact / "selected-by-pointer.png") as before, Image.open(artifact / "assigned.png") as after:
        badge = tuple(int(v * out["scale"]) for v in (340, 218, 490, 247))
        assert ImageChops.difference(
            before.crop(badge).convert("RGB"), after.crop(badge).convert("RGB")
        ).getbbox(), "Missing assignment badge"
    # Title click selects the first safe item.
    click(100, 238)
    click(3900, APPLY_Y)
    assert json.loads(assignment.read_text())["outputs"]["HEADLESS-1"]["wallpaper_id"] == "1001"
    # Turn off safe-only and select blocked/unreviewed/changed fixtures. Enter
    # isn't needed: even clicking the disabled Apply area must not restart.
    click(4064, 52)
    click(3856, 240)
    click(3760, 500)
    capture("all-verdicts.png")
    count = len((artifact / "systemctl.log").read_text().splitlines())
    for x in [700, 1000, 1300]:
        click(x, 130)
        for y in [APPLY_Y - 15, APPLY_Y, APPLY_Y + 15]:
            click(3900, y)
        assert len((artifact / "systemctl.log").read_text().splitlines()) == count
    # Change both preferences, close the gear and drag the Kit splitter.
    click(4064, 52)
    click(3990, 168)
    click(3856, 200)
    click(3760, 500)
    prefs = config / "wpe-gallery/preferences.json"
    saved = json.loads(prefs.read_text())
    assert saved["thumbnail_size"] == "large" and not saved["artwork_lighting"], saved
    subprocess.run([str(artifact / "pointer-device"), "drag", "3752", "3600", "500", "4096", "1152"], env=env, check=True)
    saved = json.loads(prefs.read_text())
    assert abs(saved["sidebar_width"] - 496) < 3, saved
    print("PASS: fractional-scale tile selection, target badge, Apply, safety, gear preferences and sidebar drag")
    print("Evidence:", artifact)
finally:
    try:
        for process in (app, pointer):
            process.terminate()
        for process in (app, pointer):
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
    finally:
        (runtime_state / "supervisor.json").unlink(missing_ok=True)

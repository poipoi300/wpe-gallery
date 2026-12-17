"""Local projects keyboard check. Run ONLY against an agent-owned headless sway.
Usage: python3 -I tests/gui_local_projects.py /path/to/private/headless-env.json [binary]

Types tests/gui_local_projects.json through a virtual keyboard. The same plan
is replayed offline by `cargo test keyboard_plan_for_the_gui_check`, which
proves its focus order, so this run checks the real compositor, toolkit and
xdg-open path. Every file lives in a scratch folder: a stub xdg-open on PATH
records what the gallery opens, and no Steam library, wallpaper service,
D-Bus session or audio device is reachable. Screenshots are evidence only.
"""
import json, os, pathlib, shutil, subprocess, sys, tempfile, time

repo = pathlib.Path(__file__).resolve().parents[1]
env = json.loads(pathlib.Path(sys.argv[1]).read_text())
binary = pathlib.Path(sys.argv[2] if len(sys.argv) > 2 else repo / "target/release/wpe-gallery").resolve()
assert env.get("WAYLAND_DISPLAY") and env.get("SWAYSOCK"), "Explicit isolated compositor environment required"
runtime = pathlib.Path(env["XDG_RUNTIME_DIR"]).resolve()
assert runtime != pathlib.Path(f"/run/user/{os.getuid()}"), "Private runtime required"
assert runtime.stat().st_mode & 0o777 == 0o700
assert pathlib.Path(env["SWAYSOCK"]).parent.resolve() == runtime
assert (runtime / env["WAYLAND_DISPLAY"]).is_socket()
outputs = json.loads(subprocess.check_output(["swaymsg", "-t", "get_outputs"], env=env))
assert outputs and all(o["name"].startswith("HEADLESS-") for o in outputs), "Refusing a non-headless compositor"
plan = json.loads((repo / "tests/gui_local_projects.json").read_text())

artifact = pathlib.Path(tempfile.mkdtemp(prefix="wpe-local-projects-"))
fixtures = artifact / "fixtures"; fixtures.mkdir()
assert str(fixtures).isascii() and " " not in str(fixtures)
(fixtures / "cover.png").write_bytes(b"cover")
(fixtures / "notes.txt").write_bytes(b"notes")
opened = artifact / "xdg-open.log"
stubs = artifact / "bin"; stubs.mkdir()
(stubs / "xdg-open").write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" >> {str(opened)!r}\n')
# Nothing in this flow may touch the wallpaper service.
(stubs / "systemctl").write_text(f'#!/bin/sh\necho "$@" >> {str(artifact / "systemctl.log")!r}\nexit 1\n')
for stub in stubs.iterdir():
    stub.chmod(0o755)
home, config, data = artifact / "home", artifact / "config", artifact / "data"
for folder in (home, config, data, artifact / "cache", artifact / "state"):
    folder.mkdir()
env.update(
    HOME=str(home), XDG_CONFIG_HOME=str(config), XDG_DATA_HOME=str(data),
    XDG_CACHE_HOME=str(artifact / "cache"), XDG_STATE_HOME=str(artifact / "state"),
    PATH=str(stubs) + ":" + env["PATH"], PULSE_SINK="wpe-tests-no-real-audio",
    WPE_GALLERY_LOG="info",
)
for key in ("NIRI_SOCKET", "DISPLAY", "DBUS_SESSION_BUS_ADDRESS"):
    env.pop(key, None)

# Build the keyboard client in the scratch folder, like gui_pointer.py's pointer.
protocol = repo / "tests/wayland/virtual-keyboard.xml"
for mode, dest in [("client-header", "virtual-keyboard.h"), ("private-code", "virtual-keyboard.c")]:
    subprocess.run(["wayland-scanner", mode, str(protocol), str(artifact / dest)], check=True)
flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "wayland-client"], text=True).split()
subprocess.run(["clang", "-I" + str(artifact), str(repo / "tests/wayland/keyboard-device.c"),
                str(artifact / "virtual-keyboard.c"), "-o", str(artifact / "keyboard-device"), *flags], check=True)
keyboard = subprocess.Popen([str(artifact / "keyboard-device")], env=env, text=True,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
assert keyboard.stdout.readline().strip() == "ready"

def send(command):
    keyboard.stdin.write(command + "\n"); keyboard.stdin.flush()
    assert keyboard.stdout.readline().strip() == "ok", command

def capture(name):
    subprocess.run(["grim", "-o", outputs[0]["name"], str(artifact / name)], env=env, check=True)

log = open(artifact / "app.log", "w")
app = subprocess.Popen(["/bin/sh", "-c", 'ulimit -f 1048576; exec "$0"', str(binary)],
                       env=env, stdout=log, stderr=subprocess.STDOUT)
try:
    # /proc/PID/environ is the parent's until exec completes.
    for _ in range(100):
        if os.readlink(f"/proc/{app.pid}/exe") == str(binary): break
        time.sleep(.02)
    environ = pathlib.Path(f"/proc/{app.pid}/environ").read_bytes().split(b"\0")
    for key in ["XDG_RUNTIME_DIR", "WAYLAND_DISPLAY", "HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME",
                "XDG_CACHE_HOME", "XDG_STATE_HOME", "PATH"]:
        assert (key + "=" + env[key]).encode() in environ, key
    assert not any(entry.startswith((b"DISPLAY=", b"DBUS_SESSION_BUS_ADDRESS=")) for entry in environ)
    app_id = "io.github.poipoi300.wpe-gallery"
    for _ in range(150):
        if app_id in subprocess.check_output(["swaymsg", "-t", "get_tree"], env=env, text=True): break
        assert app.poll() is None, "The gallery exited during startup"
        time.sleep(.2)
    else:
        raise AssertionError("The gallery window did not appear within 30 seconds")
    time.sleep(1)
    subprocess.run(["swaymsg", f'[app_id="{app_id}"]', "focus"], env=env, check=True, stdout=subprocess.DEVNULL)
    capture("00-start.png")
    # Steps that change files run in the background, and the next keys would
    # land while the dialog is busy (an fsync can take seconds under disk
    # load). Wait for each step's visible outcome before its settle pause.
    projects = data / "wpe-gallery/projects"
    def draft_files():
        found = list(projects.glob("project-*")) if projects.is_dir() else []
        return {p.name for p in found[0].iterdir()} if len(found) == 1 else set()
    def manifest():
        return json.loads(next(projects.glob("project-*/project.json")).read_text())
    def launches():
        return opened.read_text().count("\n") if opened.exists() else 0
    def log_text():
        log.flush()
        return (artifact / "app.log").read_text()
    def preferences():
        path = config / "wpe-gallery/preferences.json"
        return json.loads(path.read_text()) if path.exists() else {}
    outcomes = {
        "Create web project": lambda: {"index.html", "project.json"} <= draft_files(),
        "Open folder, just before Title": lambda: launches() == 1,
        "Open file": lambda: launches() == 2,
        "Add file;": lambda: "cover.png" in draft_files(),
        "Set as preview;": lambda: manifest().get("preview") == "cover.png",
        "Export copy": lambda: (data / "wpe-gallery/exports").is_dir() and any((data / "wpe-gallery/exports").iterdir()),
        "Enter in the path field adds it": lambda: "notes.txt" in draft_files(),
        "Remove confirmed;": lambda: "notes.txt" not in draft_files(),
        "Enter in the command field saves it": lambda: preferences().get("editor_command") == "/nonexistent/wpe-test-editor",
        "Open folder with the missing program;": lambda: "was not found" in log_text(),
    }
    for prefix in outcomes:
        assert sum(step["note"].startswith(prefix) for step in plan["steps"]) == 1, prefix
    for number, step in enumerate(plan["steps"], 1):
        for key in step.get("keys", "").split():
            send("key " + key)
        if "text" in step:
            send("type " + step["text"].replace("{fixtures}", str(fixtures)))
        done = next((check for prefix, check in outcomes.items() if step["note"].startswith(prefix)), None)
        deadline = time.monotonic() + 30
        while done and not done():
            assert app.poll() is None, "The gallery exited"
            assert time.monotonic() < deadline, f"Step {number} had no effect: {step['note']}"
            time.sleep(.1)
        time.sleep(step.get("settle", 0.5))
        capture(f"{number:02}-{step['note'].split(';')[0].split(',')[0].lower().replace(' ', '-')}.png")

    # The same outcome keyboard_plan_for_the_gui_check asserts offline.
    drafts = [p for p in projects.iterdir() if p.name.startswith("project-")]
    assert len(drafts) == 1, drafts
    draft = drafts[0]
    assert sorted(p.name for p in draft.iterdir()) == ["cover.png", "index.html", "project.json"]
    manifest = json.loads((draft / "project.json").read_text())
    assert manifest["type"] == "web" and manifest["preview"] == "cover.png", manifest
    assert (draft / "cover.png").read_bytes() == b"cover"
    assert (fixtures / "cover.png").exists() and (fixtures / "notes.txt").exists()
    assert opened.read_text() == f"{draft}\n{draft / 'index.html'}\n", opened.read_text()
    exports = list((data / "wpe-gallery/exports").iterdir())
    assert len(exports) == 1 and (exports[0] / "cover.png").is_file() and (exports[0] / "index.html").is_file()
    prefs = json.loads((config / "wpe-gallery/preferences.json").read_text())
    assert prefs["editor_command"] == "/nonexistent/wpe-test-editor", prefs
    log.flush()
    text = (artifact / "app.log").read_text()
    assert "/nonexistent/wpe-test-editor was not found" in text, "Launch failure was not logged"
    assert app.poll() is None, "The gallery exited"
    assert not (artifact / "systemctl.log").exists(), "The wallpaper service was called"
    assert not (config / "linux-wallpaperengine").exists() and not (config / "wpe-gallery/whitelist.json").exists()
    print("PASS: web template, folder and file launch through xdg-open, add, preview, validate, export, "
          "confirmed remove, editor setting and reported launch failure")
    print("Evidence:", artifact)
finally:
    try:
        for process in (app, keyboard):
            process.terminate()
        for process in (app, keyboard):
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
    finally:
        log.close()

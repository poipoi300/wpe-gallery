# v0.1 validation

Tested on Arch Linux with an NVIDIA Vulkan driver. The installed Steam library
contained 476 valid Wallpaper Engine projects; scan returned all 476 with no
skipped items.

GUI checks ran on headless sway with a 5120×1440 output at scale 1.25.
The selected GIF changed between captures while the thumbnail grid remained
unchanged. Long titles stayed inside their tiles; selecting initially by ID
scrolled the highlighted tile into view. Independent review cleared those fixes
and the viewport-scaled cache, cancellable selection decoder and platform gating.

With a static selection after decoding settled, the release app used 0.10% of one
CPU core over a 10-second sample and 360,992 KiB RSS (about 353 MiB).
These are one-system observations, including GPUI/Vulkan allocations, not
cross-platform guarantees.

Apply was tested with XDG_CONFIG_HOME pointing at a scratch directory and a
mock systemctl on PATH: it wrote HEADLESS-1's assignment and invoked exactly
--user restart linux-wallpaperengine.service. The renderer launcher was also run
on the invisible HEADLESS-1 output with scene 3633967177, FPS 240, fullscreen pause
and --silent. It stayed alive through the test. The renderer confirmed that audio
was disabled. It logged a missing MDLV mesh and needed SIGKILL after taking longer
than 10 seconds to exit following SIGTERM.

An earlier real-unit test, before isolation requirements changed, wrote the
assignment and restarted the unit. DVD Screensaver (web, 1589757429) trapped in the
renderer CEF library. The original scene 3633967177 was restored and the service
was verified active with FPS 240. The CEF investigation is tracked as upstream #9.

Checks: cargo build --release --locked; cargo test --locked (2 contract tests);
Python launcher contract suite (3 tests); cargo fmt; cargo clippy -- -D warnings.
The transitive proc-macro-error2 dependency emits a future compatibility warning.
Linux is the validated build; macOS/Windows builds and Apply backends remain future
work. Headless tests use the real local library but contain no copyrighted preview
artwork in the repository.

## v0.2 follow-up

Headless sway at 5120×1440 scale 1.25 with a real Wayland virtual pointer:
image/title selection, a held press across redraws, pointer Apply, safe-only
filtering and blocked/unreviewed/changed-item refusal passed using synthetic
fixtures and a mocked systemctl. No live windows, audio or wallpaper-service
restart were used in this follow-up. The exact old-version selection failure
was not reproduced in isolated sway or nested niri; selection now happens on
mouse-down rather than depending on a later mouse-up in the virtualized list.

Six Rust unit tests and two CLI integration tests pass. They cover missing,
malformed, safe, blocked and changed reviews; last-safe fallback revalidation;
verified renderer paths; symlink rejection; and atomic replacement during hashing.
A Python compatibility test agrees with the independent triage implementation
for hidden/Unicode file names and empty directories. Three real reviewed hashes
were also checked read-only against the user's private whitelist; no review
entries or private data are included here. Independent security review cleared
the hash-contract and file-replacement findings after their fixes.


## v0.2.2 startup repaint

The private-runtime headless sway + nested niri regression starts the gallery in
a 1331-logical-pixel column at scale 1.25. A synthetic 4 GiB sparse file keeps
verification running beyond the first configure/paint. The initial capture shows
Verifying, and the completion capture contains thumbnails without any intervening
resize or input. Subsequent same-column-count resize and fullscreen/return keep
tiles painted. Broken-whitelist capture shows its path and parse diagnostic.

The reported 0.2.1 failure was not reproduced with these synthetic fixtures.
The completion paths now update through the owning window and explicitly request
a repaint, while list height comes from its flex viewport even when initially
empty. Geometry uses the configured content viewport and observes configure
changes. Non-GUI tests cover first-configure geometry and distinct checking,
failed and completed empty states.


## v0.2.3 NVIDIA/niri repaint

Root cause of "Verifying… 0 of 464" until resize: GPUI 0.2.2 renders through
blade-graphics 0.7.1, whose `acquire_frame` turned `VK_ERROR_OUT_OF_DATE_KHR`
into a frame that is never presented and never rebuilt the swapchain. NVIDIA's
Wayland driver reports out-of-date after the first frame on niri. Every later
draw (verification progress, tiles, hit-test regions) ran but was dropped until a
size change reconfigured the swapchain. Earlier headless runs used RADV on the
integrated GPU (Mesa's device selection), not NVIDIA, which is why they passed.

Validation used private headless sway (5120×1440, scale 1.25) with nested niri
using the user's layout/window rules, NVIDIA Vulkan forced (`ZED_DEVICE_ID`), the
real 464-item library with evicted page cache and the real whitelist read-only,
and the gallery unfocused while verification finished. With the test layer, the
installed 0.2.2 reproduced the report exactly (0 of 464, Verifying, no tiles);
0.2.3 recovered the swapchain and painted 438 verified tiles without resize.
`tests/gui_startup.py` fails on 0.2.2 and passes on 0.2.3; `tests/gui_pointer.py`
passes. Idle after verification: 0.0–0.1% of one core; GPUI still answers
compositor frame callbacks (about one wakeup per refresh) while mapped.


## Scroll performance, thin banners and details footer

Headless sway (gles2) at 5120×1440@240 Hz, scale 1.25, fullscreen, with the real
464-item library (scratch copies of whitelist and hash cache) and a virtual
pointer scrolling 10 px per event at 240 events/s, reversing every 2.5 s. A
local, uncommitted instrumentation patch logged per-second render intervals and
main-thread CPU (`/proc/thread-self/schedstat`); eu-stack sampled the main
thread, and a watchdog captured stacks inside frames longer than 30 ms.

Before: every new-row phase dropped to 65–80 renders/s with single frames of
130–240 ms and 10–13 ms main-thread CPU per frame. All captured long frames were
shaping tile titles: GPUI keeps a shaped line only while consecutive frames use
it, and cosmic-text compiles a new shaping plan per run (worse with CJK
fallback). After: titles are shaped once (prewarmed in 2 ms idle slices) and
painted from a cache; over two 10 s runs the longest frame interval was 8.9 ms,
main-thread CPU 1.2–2.0 ms per frame, 134–143 renders/s. In this environment
about 80% of each frame is spent waiting in present for the GPU/compositor; the
same wait capped the old build at 150/s between hitches.

With an animated GIF selected and no input, the old build re-rendered at 141/s
(27% of a core) because GPUI requests a frame every refresh for multi-frame
images; frames now advance on a timer, 12 renders/s and 3% for an 80 ms GIF.
A painted path (first try at the disclosure chevron) routed every frame through
a window-sized multisampled texture and halved the rate; it is an SVG instead.

tests/gui_pointer.py passes with the Apply button pinned to the details footer.
Screenshots covered the grid, collapsed and expanded review details, the bottom
fade with a hovered title scrolling, and Blocked/Unreviewed tile chips.


## Issue #9 CEF web startup diagnostic and reproducer

Investigated the web-wallpaper `SIGTRAP` (`close symbol missing`) failure tracked
by upstream `Almamu/linux-wallpaperengine#628` and CEF `#4066` without modifying
permanent environments, launcher load paths, packaging flags, or browser sandbox
settings.

- **Static ELF64 diagnostic (`wpe-gallery --diagnose-renderer`):** Read-only
  inspection of `/usr/bin/linux-wallpaperengine` resolves the Arch wrapper script
  to `/opt/linux-wallpaperengine/linux-wallpaperengine` (`r643.a0ddce58-2`),
  identifies direct `DT_NEEDED` `libc.so.6` ahead of transitive `libcef.so` via
  `liblinux-wallpaperengine-lib.so` (alongside bundled `/opt/linux-wallpaperengine/libcef.so`),
  and reports `cef_link_order_affected` with safe user guidance. Offline Rust unit
  tests and `tests/safety_cli.rs` cover synthetic affected, fixed (`libcef.so`
  before `libc.so.6`), wrapper, no-CEF, missing, and corrupt binaries without
  executing them.
- **Supervisor `SIGTRAP` reporting:** Unit tests in `src/renderer/supervisor.rs`
  verify that when a launch plan containing a `web` wallpaper traps with `SIGTRAP`
  before presenting on an affected binary, the supervisor keeps the running
  wallpaper active and reports the upstream `#628` diagnosis and safe guidance,
  while non-web `SIGTRAP` failures are not misattributed.
- **Isolated synthetic reproducer (`tests/cef_startup_repro.py`):** Offline unit
  tests (`tests/test_cef_startup_repro.py`, 7 tests) verify fixture generation,
  black-frame rejection and stdlib RGBA/filtered/corrupt PNG decoding, trial
  classification, isolation refusal guards (socket/symlink/traversal/D-Bus/DISPLAY),
  process-group cleanup after leader `SIGTRAP`, and stub execution. An isolated
  headless Sway + private Xwayland + private D-Bus run on AMD Radeon `renderD129`
  (no Steam, Workshop items, live audio, or live services; child `/proc/<pid>/environ`
  verified) reproduced `SIGTRAP` (`-5`) with `close symbol missing` on the
  unmodified renderer for the synthetic web fixture while the synthetic scene
  baseline rendered a non-blank purple frame (`1024×768`, center `rgb(102, 51, 178)`).
- **Isolated GPUI UI & pointer regression:** `tests/gui_pointer.py` passed on
  headless Sway (`5120×1440`, scale `1.25`, `renderD129`). Isolated captures at
  `1440×900` (default `344px` and narrow `MIN_SIDEBAR = 268px`) verified that
  scene/video-only libraries show no header warning, mixed libraries surface the
  matte warning `Renderer warning` diagnostics popover anchored cleanly inside
  the library pane, and selecting a web wallpaper renders the compact high-contrast
  matte warning card in the inspector above the metadata rows without clipping.
- **Remaining open scope for `#9`:** Exact Steam Workshop `1589757429` (DVD
  Screensaver), NVIDIA/niri sessions, and real systemd service validation remain
  unverified and keep `#9` open until an upstream link-order fix lands.

## Issue #3 scene properties

- A synthetic launcher test reproduced the original rejection of assignments
  with overrides and then passed with typed Boolean, slider, color, choice
  and file arguments. It exercises incompatible output assignments, the
  revalidated last-safe set and a missing user-selected file.
- The installed renderer's list-properties mode accepted the generated argument
  pairs for two synthetic scenes in a private runtime and D-Bus session.
  It applied each shared flag to both projects. The test used synthetic assets
  and exited before rendering or starting audio.
- The isolated GPUI test covers keyboard entry, validation and return to the
  gallery. On a private headless Sway compositor, synthetic pointer checks
  verified that Save remembers settings across relaunch and Apply sends
  them to the stub supervisor. The inspector was reviewed at 344 px and 268 px.
- No Steam data, user audio devices or live wallpaper services were used.
  The renderer provides shared readiness, so independently applied values for
  different displays remain contingent on upstream support.

## Issue #6 playback and preview motion

- A GPUI regression injects the result of a selected GIF decode into an inactive
  window. The base advanced the GIF. The candidate holds the frame with no
  timer, starts once the visible window is active, and holds the new frame on
  deactivation.
- Synthetic three-frame GIF, headless Sway, 1280×800 at 60 Hz. In a three-second
  trace sample the visible GIF advanced 14 times. There were zero advances
  when hidden, fully scrolled out of the inspector, or disabled by preference.
  The frame resumed advancing after switching back and after scrolling back.
  With lighting off, a wide GIF also stopped when its image was clipped but its
  preview padding remained visible. That case advanced 5, 0 and 5 frames across
  three 1.2-second samples before clipping, while clipped and after returning.
  In a separate three-second sample at default log level, gallery process CPU
  time with the preview scrolled out fell from 210 ms on the base to 40 ms.
  These are observations from one private compositor on Radeon `renderD129`.
- The private GPUI run exercised the settings gear, keyboard focus, Escape and
  saved motion across relaunch. Enter on the focused Cancel button reproduced an
  unintended save before the keyboard fix, then dismissed the dialog without
  saving after the fix. Forward and reverse Tab wrap between the FPS field and
  Save inside the dialog. Saving 60 FPS, 25% volume, keep-playing,
  hidden particles and audio processing off left the mock service untouched.
  Apply used the existing service command stub, and the verified argument
  preview included all five settings. The dialog was checked at 344 px and
  268 px inspector widths.
- Packaged linux-wallpaperengine `r643.a0ddce58-2` advertised the flags in help
  and accepted the generated arguments in list-properties mode with a
  synthetic scene and a private D-Bus session. Playback and audio device
  behavior were not part of the parser-only run. Offline Rust cases cover the
  original defaults, prior-version renderer help, invalid settings, a failed
  capability probe and bounded help output.


## Issue #6 fullscreen rules, automute and video decoding

- Packaged linux-wallpaperengine `r643.a0ddce58-2` (Arch
  `linux-wallpaperengine-git`). Its `--help` is kept as a unit-test fixture,
  and every option the dialog uses is detected from it. A trimmed copy
  without `--hwdec`, `--noautomute` and `--fullscreen-pause-ignore-appid`
  checks the per-option fallback.
- Fullscreen ignore list, real renderer: private headless Sway with two
  640×480 outputs on Radeon `renderD129`, a private D-Bus session, no audio
  server and the synthetic `vortex` scene on `HEADLESS-1`. A GTK 4 window
  with app ID `org.example.FullscreenProbe` went fullscreen and focused on
  `HEADLESS-2`. Two `HEADLESS-1` captures one second apart were compared.

  | Ignore entries | Before | Probe fullscreen | After it closed |
  | --- | --- | --- | --- |
  | Gallery only | Moving | **Still** | Moving |
  | Gallery and `FULLSCREENPROBE` | Moving | **Moving** | Moving |
  | Gallery and `FULLSCREENPROBEX` | Moving | **Still** | Moving |

  A matching part of the ID, in different case, kept the wallpaper playing.
  A non-matching entry did not, and the gallery entry before it did not stop
  the renderer from reading later entries. A pause on one display also
  stopped the wallpaper on the other.
- Parser-only, same renderer, `--list-properties` with a private D-Bus
  session: `--volume 51 --noautomute --hwdec nvdec-copy`, `--silent --hwdec no`
  and repeated `--fullscreen-pause-ignore-appid` entries exited 0. In this
  mode the renderer also accepted an invalid `--hwdec vaapi`, so this run only
  shows the flags parse. The renderer passes `--hwdec` to libmpv for video
  wallpapers. Decoder behavior and automute were not exercised. The automute
  description in the README follows the
  [renderer source](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Audio/Drivers/Detectors/PulseAudioPlayingDetector.cpp#L29-L32).
- Isolated GPUI desktop run in a private headless Sway session at 1280×800 and
  820×560. The test started from a version 1 file that kept playing over
  fullscreen apps. The ignore list and Other apps’ sound were disabled, each
  with a hint. Choosing Pause enabled the list. Typing a volume enabled Other
  apps’ sound without reopening the dialog. Save wrote version 2 with
  `["mpv","steam_app_"]` from `mpv, steam_app_, MPV`, Keep sound, volume 40
  and Software decoding. An entry of `-x` showed an error and left the file
  byte-identical. Two-line ignore-list errors, `-x` at 1280×800 and a long
  entry at 820×560, kept the whole dialog on screen. Errors quote at most 20
  characters of an entry. A GPUI layout test checks that the ignore list
  keeps its full width in both states. Before the layout fix the enabled list
  was 18 px wide in that test.
- Offline Rust cases: version 1 migration with the original bytes, unchanged
  default arguments without probing, rejection and preservation of unknown
  fields, newer versions and hostile entries (`-x`, `--screen-root`,
  whitespace, commas, non-ASCII, length and count limits, repeats, the
  gallery ID).
  They also check one argument per entry, automute only above volume 0 with
  volume support, and the launcher's argument preview. A hostile file falls
  back to the defaults and is left byte-identical.

## Issue #6 live audio diagnostics

- Sandbox: every process ran under bubblewrap 0.13.1 with an empty `/run`,
  no network, its own PID and IPC namespaces, and only `/dev/dri` from the
  host's devices. `XDG_RUNTIME_DIR`, `HOME`, `XDG_CONFIG_HOME` and the D-Bus
  session were private. The bus config had no service directories. PipeWire
  1.6.12, WirePlumber 0.5.21 and pipewire-pulse ran there. WirePlumber had
  ALSA, ALSA MIDI, Bluetooth, Bluetooth MIDI, V4L2 and libcamera monitoring
  off, along with logind support and seat monitoring. A null sink
  `agent-test` (Agent-Test-Null) was the default. The only sink was
  `agent-test` and the only source was its monitor. `pw-dump` showed no ALSA,
  V4L2, libcamera or Bluetooth nodes, and `/dev/snd` did not exist.
- Audit, run with the wallpaper playing and again after the GUI checks:
  every process's `HOME`, `XDG_RUNTIME_DIR`, D-Bus, Pulse and PipeWire
  variables pointed into the run directory. No process had `DISPLAY`,
  `NIRI_SOCKET`, an accessibility bus or an SSH agent. No process held a
  sound or video device. Every Unix socket path was inside the run
  directory, every socket peer was a process in the sandbox, and there were
  no TCP or UDP sockets. A decoy process with the real `HOME` and a socket
  outside the run directory were both caught.
- Real `wpe-gallery-launch` and linux-wallpaperengine `r643.a0ddce58-2` on
  private headless Sway 1.12 at 1280×800, using Radeon `renderD129`. The
  scene was the synthetic `spectrum` scene with a looping 440 Hz tone added.
  It declares audio processing, and its saved volume was 50.
  `wpe-gallery --audio-status` reported:

  | Step | Summary | Output | Records |
  | --- | --- | --- | --- |
  | Before the launcher | `not_running` | | |
  | Started | Playing on Agent-Test-Null | 100%, sound now | Monitor of Agent-Test-Null |
  | `paplay` plays a tone | Automuted by `paplay` | 100%, silent now | Monitor of Agent-Test-Null |
  | Keep sound saved, launcher reloaded | Playing, started with `--noautomute` | 100%, sound now | |
  | Mixer volume 40% / 60% | Playing | 40% / 60%, sound now | |
  | Mixer mute | Muted in the system mixer | 40% / 60%, muted, silent now | |
  | Mixer volume 0% | Mixer volume 0% | 0%, silent now | |
  | `pactl` and `parec` not on `PATH` | `tools_missing` | | |
  | `PULSE_SERVER` names no server | `server_unavailable` | | |
  | Launcher stopped | `not_running` | | |

  The renderer was the launcher's direct child with the expected command
  line. Setting `PULSE_SERVER` to the private socket gave the same report.
  In a run without the gallery window, the renderer started by the reload
  opened its record stream. In the run above, the gallery window covered the
  wallpaper during the reload. The new renderer's audio-processing client
  connected, but its record stream did not open before the run ended, so the
  later rows list no source. The report shows only record streams the server
  lists.
- An Opus review found that a mixer mute or 0% on one of several outputs was
  not reported and that odd PID text was read differently from the
  renderer. Both are fixed and covered by the tests above.
- Two faults found by this run are fixed, with tests that failed before the
  fix. First, apps that connect through pipewire-pulse carry the server's PID
  in `pipewire.sec.pid`. The renderer's record stream was therefore not
  matched to it, and the PID the app reports is used instead. Second, a
  record stream that had not connected yet was shown as "an unknown device"
  and is now left out.
- `pactl` JSON from these runs is kept as unit-test fixtures, with the user
  name and host name replaced and machine IDs and run paths removed. The tests cover matching streams to
  renderers, the renderer's automute rule (paused and mixer-muted streams
  count, a zero-volume stream or one with no reported PID does not, an
  average decides between channels, and the PID is read like C `strtol`), the
  order of causes, including a mixer mute on one of several outputs, two renderers
  during a switch, web and video labels, levels, a fake `/proc` and stub
  tools. They also check the helper runner, which kills a grandchild that
  ignores SIGTERM and caps output.
- GUI captures from the same sandbox at 1280×800 and 820×560 show the
  automuted, uneven-volume, playing and not-running reports over the playback
  dialog, with its footer in view. A GPUI test steps through every status,
  checks that Tab stays in the Live audio dialog and that Escape closes only
  that dialog, and returns focus to **Check live audio…**.
- Not validated: web wallpaper audio, because CEF does not start with this
  renderer (#9); video wallpaper sound, whose label is covered by unit tests
  only; a PulseAudio daemon, which is not installed; and a mute caused by a
  fullscreen window.

## Issue #6 pointer interaction and parallax

- Sandbox: the same bubblewrap setup and private PipeWire as the live audio
  run, with private headless Sway at 640×480 on Radeon `renderD129`. The
  audit found no process using a runtime directory, home, D-Bus or socket
  outside the run directory, no `DISPLAY` and no network sockets.
- linux-wallpaperengine `r643.a0ddce58-2` ran directly with `--silent
  --no-audio-processing --fps 30` and `WAYLAND_DEBUG=client`. A wlr virtual
  pointer moved to (100, 100) and then (540, 380), with a capture 4 s after
  each move. Each move is a 1 px nudge and then the point, because the
  renderer only reads the pointer position from motion events, not from
  `wl_pointer.enter`.
  - A full-screen layer coloured by `g_PointerPosition`: with the pointer on,
    the centre pixel was (40, 53, 76) and then (215, 202, 76), matching the
    two positions, and the wallpaper surface got `wl_pointer.enter` and
    three `motion` events. With `--disable-mouse` it stayed (0, 255, 76),
    the corner value, and no pointer events arrived.
  - A 240×160 tile with `parallaxDepth` 0.5, in a scene with camera
    parallax at amount 1 and delay 100. A text layer's script logged
    `input.cursorScreenPosition` whenever it changed.

    | Flags | Tile left, top at each position | Script cursor, in order |
    | --- | --- | --- |
    | none | (196, 158), then (200, 162) | 0.0, 0.0; 0.5, 0.5; 0.2, 0.8; 0.8, 0.2 |
    | `--disable-parallax` | (200, 160) both | same as above |
    | `--disable-mouse` | (188, 170), then (182, 174) | 0.0, 0.0 only |
    | `--disable-mouse --disable-parallax` | (200, 160) both | 0.0, 0.0 only |

    With the pointer off, parallax still ran and moved the tile toward a
    corner, so pointer Off also passes `--disable-parallax`.
- The renderer found no system font in this setup, so the text layer ships
  its own.
- Unit tests cover:
  - help detection;
  - the flags for each combination;
  - renderers with only one of the two options, where pointer Off is
    reported unavailable rather than leaving parallax to drift;
  - a default save that omits both keys, so an older launcher still reads it.

  A launcher test checks that `--renderer-args` passes both flags for a saved
  pointer Off. A GPUI test checks that Parallax cannot be changed while
  pointer interaction is off, whether it is turned off in the dialog or
  saved off, and can be once it is on.

  Each of these mutations made a test fail:
  - the coupling removed;
  - pointer Off allowed with `--disable-mouse` alone;
  - the new keys always written;
  - the launcher passing only the saved Parallax choice;
  - the Parallax row left enabled.
- Older launchers: an Opus adversary built the launcher from the base
  commit. With a playback file holding fps 60, volume 40 and no new keys, it
  passed `--volume 51 --fps 60`. Adding `"disable_mouse": true` made it
  report an unknown field and use all defaults (`--silent --fps 240` from
  `WPE_FPS`). The README notes this for upgrades.
- GUI captures from the sandbox at 1280×800 show both rows with pointer
  interaction saved Off, and Parallax disabled with Off shown. At 820×560
  Pointer interaction is in view and Parallax is below it in the scrolling
  options.
- Not validated: web wallpapers, because CEF does not start with this
  renderer (#9); X11, where the renderer reads the pointer differently; and
  a renderer with only one of the two options.

## Issue #4 playlists and schedules

- Fake clocks and seeded shuffle cover ordered and randomized cycles, configured
  intervals, a schedule due during an app rule, release into rotation, and a
  repeated local hour. A temporary socket supplies synthetic niri app IDs and
  distinguishes unavailable IPC from an unfocused desktop.
- Temporary assignment files and stub execution verify exact display endpoints,
  synchronized and selected targets, preservation of unrelated groups, Span
  membership and a queued manual override. The renderer request test revokes
  an automatic request before worker cleanup, with the original assignment
  preserved. The current renderer also accepts the existing manual request
  format.
- Private headless Sway with Mesa Radeon at 1280×800 used synthetic installed
  wallpapers and profiles. The gallery opened the dialog from the gear and with
  Ctrl+Shift+L. Creating a playlist, adding two entries, changing their order,
  and saving a 60-second synchronized shuffle produced the expected settings.
  All three tabs were visually checked. No live audio, library, account or
  wallpaper service was used.

## Issue #23 focused controls in scrolling dialogs

- GPUI tests Tab and Shift+Tab through every control of the scrolling areas
  and assert each focused row or field lies whole inside its viewport. They
  cover Local projects at 1280×600, with 9 drafts and 14 files so both nested
  lists scroll; Wallpaper playback at 820×560; and Playlists and schedules at
  700×480, where a wrapping row is taller than the area. They also check that
  the Editor command field, focused by its toggle before it is first drawn,
  scrolls into view. Disabling the follow step, the top alignment, the nested
  list follow, the retry for newly drawn controls, or any of the added focus
  targets makes at least one test fail.
- On private headless Sway at 1280×600 with Mesa Radeon, the keyboard plan in
  tests/gui_local_projects.json passed. The captures show the file path field
  and the Editor command field fully in view at the bottom of the scroll area
  when they take focus. At 820×560, tabbing through Wallpaper playback scrolled
  each option into view down to Audio processing.
- Kit's scroll wrapper had dropped the playback options' row gap. The new area
  keeps it, so the options are spaced as designed and scroll sooner. At
  1280×800 the list now scrolls after Fullscreen apps, and at 820×560
  Pointer interaction sits at the fold, unlike the Issue #6 captures.

### Inspector body (#25)

- A GPUI test at 1080×480 gives the selected wallpaper a review, two
  collections, four property rows with a saved override, audio processing and
  a long description, so the inspector body is far taller than its 363-pixel
  area. Shift+Tab and then Tab through it must reach the favourite, Wallpaper
  playback, the Workshop links, each collection, New collection…, the
  Properties heading, each property row, Reset all and Save properties, and
  Review details, each whole in view. A click on a property row's label then
  leaves the scroll position unchanged, and F6 shows the focused first row
  again after a wheel scroll moved it away. Removing the follow step fails the
  test at Review details, and letting the whole Properties section take focus
  fails it too.
- On private headless Sway at 1280×800 with synthetic items, one with four
  properties, Shift+Tab from the grid moved through Apply, Review details,
  each property control, the Properties heading, New collection…, Open in
  Steam, Open Workshop page, Wallpaper playback… and the favourite. The body
  scrolled down and back up so each focus ring stayed fully visible. F6 from
  the grid then focused the first property row in view, Tab walked the rows,
  and Escape returned to the grid.

### Selecting another wallpaper (#30)

- A GPUI test at 1080×480 with two wallpapers whose long descriptions make
  the inspector scroll wheels the body down, then chooses the shown
  wallpaper again and reloads the library, with reviews held back so the
  inspector is drawn empty until they are checked again. Both keep the
  scroll position. Right and Left then open the other wallpaper at the top.
  Without the reset, Right left the body 1403 pixels down.

### Enter and Tab on focused controls (#29)

- A GPUI test gives the selected wallpaper a review, audio processing, two
  collections and two displays. It checks that Enter applies and Tab moves to
  the next display while the grid has focus. Then it presses Tab 40 times from
  the Apply button. At every control, header and inspector alike, the test
  checks that the keymap binds Enter to nothing that applies and Tab to
  nothing that changes the display. It also checks that each Tab moves focus
  and leaves the display alone, and that the walk reaches the header, the
  favourite, Review details, Wallpaper playback, the Workshop links, each
  collection and New collection….
- A second test checks three things:
  - Enter, Space and Enter on the favourite toggle it and keep focus there,
    and a mouse click on it returns focus to the grid.
  - Enter on a collection checkbox toggles it without applying.
  - On the Apply button, Enter key-down doesn't apply and the key-up click
    does.
- What makes each test fail:
  - Binding Enter or Tab back to the whole gallery fails both tests.
  - Leaving the marker off the browsing pane fails the walk in the header.
  - Refocusing the grid after a keyboard click on the favourite fails the
    second test, and so does never refocusing it after a mouse click.
- On private headless Sway at 1280×800 with synthetic items, F6 and three
  Shift+Tab presses focused the Morning checkbox. On main, Enter toggled
  Morning and also started Apply ("Applying…"). Tab left focus on Morning, so
  Space toggled it back. With the fix, Enter only toggled Morning. Tab moved
  to New collection…, and Space opened its dialog with Morning still checked.

### Keyboard focus around the grid and controls (#31)

- GPUI tests, on the #29 fixture:
  - Escape on the sort direction button, the favourite and a collection
    checkbox returns focus to the grid, where Enter applies again.
  - Review details focused, Right selects a wallpaper without a review: the
    grid takes focus and Left still moves. Apply focused, a manual change
    disables it: the grid takes focus and Right still moves.
  - With a dialog open, a focused control inside it that disappears leaves
    focus out of the grid behind the dialog.
  - Space and Enter on the sort direction and Refresh buttons press them and
    keep focus there; a mouse click presses them and returns focus to the
    grid.
  - New collection… pressed with Space or Enter: Escape, Enter on Create, and
    an Enter held long enough to repeat each close the dialog with focus back
    on the button, without opening it again. Clicked, the dialog returns focus
    to the grid.
  - An Enter released with Shift held ends its press, so the next Enter on
    another button clicks it, and a Space overlapped by an Enter still clicks
    on its own release.
- What makes each test fail:
  - On main, the four tests for the issue's items fail.
  - Refocusing the grid behind an open dialog fails the dialog test.
  - Letting a key-up click whatever has focus reopens the dialog after Enter
    on Create. Recording focus again at a held key's repeat reopens it after
    the held Enter. Keeping a press through a release with Shift held, or
    tracking one press at a time, fails the last test.
- On private headless Sway at 1280×800, with two synthetic reviewed items,
  driven by a virtual keyboard, each check ran on main and with the fix:
  - Ctrl+F and four Tabs focused the sort direction button. On main, the
    first Space sorted descending and moved focus to the grid, so the second
    did nothing. With the fix, the button kept its focus ring and the second
    Space sorted ascending again.
  - Morning focused, Escape: on main, Morning kept focus and Shift+Tab moved
    to Evening. With the fix, the grid took focus and Shift+Tab moved to
    Apply.
  - Wallpaper playback… focused, Left selected the item that isn't
    audio-reactive, so the button went away. On main, Right then did nothing
    and Ctrl+F no longer focused search. With the fix, Right selected the
    first item again and Ctrl+F focused search.
  - New collection… focused, Space opened the dialog, and "Night" then Enter
    created the collection with the selected item. On main, focus went to the
    grid and Tab showed no focused control. With the fix, New collection… kept
    its focus ring and no dialog opened again. Tab moved to Review details.

### Keyboard focus after menus, popovers and dialogs (#32)

- GPUI tests, on the #29 fixture:
  - Scope menu, opened by a click on its trigger after Shift+Tab reached it:
    Down, Down, Enter shows Favourites and returns focus to the trigger,
    without applying. Escape also returns there. A click on All wallpapers,
    or a second click on the trigger that closes the menu, returns focus to
    the grid.
  - Filters, opened the same way: Escape returns focus to the trigger;
    closed by a second click on the trigger, focus goes to the grid.
  - With a collection shown, Rename collection… chosen with Enter: Escape on
    the dialog returns focus to the scope trigger. Delete collection…
    chosen by a click: Escape returns focus to the grid.
  - Gallery settings, opened by a click on the gear after Shift+Tab reached
    it: Tab and Space reach Local projects…, and Escape on its dialog returns
    focus to the gear.
  - A press whose key-up can't reach the gallery (focus on a dialog control
    that went away, or on nothing behind a dialog) does not swallow the next
    Space or Enter on Refresh.
  - Shift+Enter or Shift+Space down on Refresh, Shift up, then the key up
    clicks Refresh, as gpui does on its own.
- What makes each test fail:
  - On main, all six fail.
  - Not sending focus to the grid when a menu closes by mouse, before a
    dialog opened by mouse, or after a popover closed by mouse fails the
    scope menu, dialog and Filters tests in turn. Without the window mouse
    listener all three fail. Sending a popover closed by keyboard to the
    grid fails the Filters and settings tests, and focusing the grid again
    in `open_local_projects` fails the settings test.
- On private headless Sway at 1280×800, with two synthetic reviewed items,
  driven by a virtual keyboard and a virtual pointer, each check ran on main
  and with the fix:
  - Ctrl+F and Tab focused the scope trigger; a click opened it; Down, Down,
    Enter showed Favourites. With the fix, the trigger kept its focus ring
    and Tab moved to Filters. On main, no control showed focus.
  - A click opened Filters; Escape closed it. With the fix, Filters showed
    its focus ring and Tab moved to the sort menu. On main, no control
    showed focus.
  - A click on All wallpapers in the scope menu: on both, Left then moved
    the grid selection.
  - Ctrl+F and Tab focused the scope trigger, then two clicks opened and
    closed its menu: on both, Tab then showed no focused control.
  - Evening chosen with the keyboard, then Rename collection… with Up, Up,
    Enter, then Escape: with the fix, the trigger showed its focus ring and
    Tab moved to Filters. Delete collection… clicked, then Escape: on both,
    Tab showed no focused control.

### Held keys after focus moves (#34)

- GPUI tests, on the #29 fixture, send key repeats as the platform does
  while a key is held:
  - Filters opened by a click: Escape closes it back to its trigger, and two
    repeats leave focus there. A new Escape then moves to the grid.
  - Scope menu opened by a click with the grid focused: Down, Enter chooses
    All wallpapers and returns focus to the grid, and two Enter repeats don't
    apply. A new Enter then applies.
  - A held Right walks the grid, and a held Shift+Tab moves on through the
    controls.
  - When their key-up never came, an Escape acts again after another key,
    and an Enter after the window loses activation.
  - Enter held on Refresh as focus leaves the gallery: the grid takes focus,
    and a repeat doesn't apply there. A new Enter then applies. Enter down
    in a dialog, then focus lost behind it: the next Enter on the grid
    applies.
- What makes each test fail:
  - On main, the Filters and scope menu tests fail: the Escape repeats move
    focus to the grid, and the Enter repeats apply.
  - Never stopping a repeat fails those two. Stopping every repeat, or
    tracking Tab, fails the held-key test. Keeping a press through another
    key or a deactivation fails the key-up test, and keeping it through its
    key-up fails the first two. Ending the press whenever focus is lost, or
    never when focus is lost behind a dialog, fails the focus-loss test.

### Opening menus and popovers from the keyboard (#33)

Kit 0.5.1 opens popovers and dropdown menus only on a mouse press, so the
header and inspector menus and popovers are controlled kit popovers that the
gallery opens on a keyboard click of the trigger (`src/ui/popup.rs`).

- GPUI tests, on the #29 fixture:
  - Scope, sort and display menus, each reached with Shift+Tab: Enter, Space
    or Down opens the menu with focus inside it, and a second Enter chooses
    the first item (All wallpapers, Title, DP-1) and returns focus to the
    trigger without applying or opening the menu again. Down on a trigger
    leaves the grid selection alone, while Down on the grid, with twelve
    wallpapers, moves it.
  - Filters, Diagnostics and Gallery settings: Enter or Space opens the
    popover with focus inside it, and Escape returns focus to the trigger.
    Opened by Enter and closed by a click on the trigger, Filters sends focus
    to the grid. Diagnostics and the sort menu, opened by a click, stay open
    when the gallery draws again.
  - Diagnostics, open when a refresh hides its trigger, comes back closed: a
    click on the trigger opens it.
  - Filters opened by Enter keeps focus through a window resize; see #35.
  - Filters opened by a click, then a click on the scope trigger: the scope
    menu's opener is the grid, not the closing popover's focus.
  - Scope menu opened by a click, then a click on the Filters trigger:
    Filters keeps focus and Escape closes it. Before, the menu closed by
    mouse sent focus on to the grid, and Escape did nothing.
  - Keys held through two repeats, unmarked as on X11 and marked held as on
    Wayland (#34): Enter on the scope trigger opens the menu on its key-up
    with nothing chosen, and Enter held again chooses All wallpapers without
    opening it again; Space on Filters opens it with no filter on, and
    Escape held there closes it back to the trigger; Down on the scope,
    sort and display triggers opens each menu on its first item and leaves
    the grid selection alone. Without #34's stop, the Down and Escape tests
    fail; without #31's dropped key-up, the Enter and Down tests do.
- What makes each test fail:
  - On main (d837ec2), every test above fails: the menus and popovers
    don't open from the keyboard, the opener is the closing popover's
    focus, and Filters opened as the menu closes doesn't keep focus (fixed
    first, in its own commit).
  - Each mutation was applied alone; every one fails at least one test:
    no keyboard click open; no focus into a popover opened by keyboard; no
    first item selected; no Down listener; the open state not recorded on
    a mouse open; no opener set on a keyboard popover open; a menu kept
    across opens; the opener recorded inside an open popup; the menu close
    hook taking a new popover's focus; Diagnostics kept open while undrawn;
    and, from #31, the key-up of a moved Enter not dropped (the menu then
    opens again). The resize test's mutation, a new kit state not given the
    focus of the old one, no longer applies: #35 removed the code that
    handed focus over.

### Keyboard focus across a window resize (#35)

The library split keeps one element id. Its panel layout is a separate
state keyed by the window width, so each width still lays the panels out
afresh and the inspector stays at its saved width instead of scaling with
the window.

- GPUI tests, on the #29 fixture:
  - Filters, Refresh, the favourite button and Apply, each reached with
    Shift+Tab, keep focus through a window resize.
  - Filters opened by Enter, with or without Tab onto a control inside,
    keeps focus through a resize, and Escape returns focus to its trigger.
  - The inspector stays at its saved 344 px when the window grows to 1600
    and shrinks to 1000.
- What makes each test fail:
  - On main (d6b59b3), the window width in the split's id gave every
    header and inspector control a new focus handle on each resize: the
    focus tests fail, and Escape from Filters goes to the grid. The
    inspector-width test passes there.
  - Putting the window width back in the split's id fails the focus tests.
    Using one layout for every width fails the inspector-width test
    (408.5 px at 1600).
- On private headless Sway at 1600×1000 with a synthetic library, a stub
  `systemctl` and no sound server, resizing the output with `swaymsg`:
  Filters, reached with Ctrl+F and Tab twice, kept its focus ring at 1300
  px wide, and Enter then opened it; resized to 1700 with it open, Escape
  returned focus to the trigger. Apply, reached with Shift+Tab, kept
  its focus ring, and Shift+Tab then moved on to Review details. The main
  build lost both: Enter after the resize applied the wallpaper from the
  grid, and Shift+Tab started again at Apply.

## Issue #7 local projects

- Offline Rust tests cover image and video drafts, all four folder import
  types, packed scenes, metadata conflicts, file and path checks, and
  no-replace export. The GPUI tests reproduced a path with a trailing space
  opening the wrong folder and undo carrying text between drafts. Both regressions
  pass with the local-project dialog.
- On private headless Sway at 1152×820 with Mesa Radeon, the gallery opened
  Local projects from the gear and the keyboard. It created drafts from a
  generated image and video, imported a scratch web project, saved a multiline
  description, recovered from a missing entry file, and exported a separate
  copy. The folder and export clipboard paths matched their destinations. Escape
  returned to the gallery, including after discarding a pointer edit, and the
  saved metadata appeared after restart. The whitelist and wallpaper assignments
  were untouched.

## Issue #7 assets, external editor and web template

- Offline Rust tests in `tests/project_assets.rs` cover:
  - listing files with their types, sizes and Main/Preview roles
  - adding copies and refusing name collisions (including case-only ones),
    links, hard links, FIFOs, folders and non-portable names
  - replacing a file only if it still matches the listing and keeps its
    extension
  - refusing to remove the main file or a scene's package; removing the
    preview clears its manifest field byte-for-byte
  - setting an image preview, including repairing a draft whose preview was
    deleted outside the app
  - refusing changes while Workshop fields are present
  - unreferenced-file hints for image, web and scene drafts
  - a scene package that is replaced must still contain its entry
  - the web template validates, exports and re-imports
  - no staging folder is left behind
- An earlier build leaked its `.incoming-` staging folder: the folder was
  addressed through a `/proc/self/fd` path whose descriptor had closed. The
  listing test caught it, and the parent descriptor now outlives the folder.
- `tests/editor.rs` runs stub scripts through `/bin/sh` and covers:
  - exact argument passing for a target containing spaces, `$HOME`, `;`, `*`,
    quotes, a backslash and a newline
  - a non-zero exit after a megabyte of standard error, reporting its last
    lines
  - standard error that is a file, never a pipe
  - a missing program
  - a long-running editor left in its own process group

  Unit tests cover the command parser and the xdg-open exit-code messages.
- GPUI tests drive the dialog with temporary stores and preferences:
  - opening a file with the saved command
  - a missing program and a failing tool's output in the status line
  - add, set preview and confirmed remove
  - the web template
  - refusing an invalid editor command
- An offline replay of `tests/gui_local_projects.json` caught a real problem.
  After **Add file**, focus fell on the now-disabled button. Review found the
  same after Set as preview, Remove and Keep file. Focus now returns to the
  path field after every file action, and the trace shows no step without
  focus. The replay drives the whole gallery with key-down and key-up events.
  As on Linux, named keys carry no text, and text steps are inserted directly.
  It creates a web draft and opens its folder and `index.html`. It adds a file
  and makes it the preview, validates and exports. It adds a second file with
  Enter, cancels its removal with Escape, then removes it. Last, it saves a
  missing program as the editor and checks the failure.
- Review measured the first reference scan at 417 s for a debug-build web
  draft with 2,000 files and a 4 MiB script, all while holding the project
  lock. Each text file is now split once into name tokens. The same draft
  lists in about a second, and a regression test covers it. Review also found
  two problems: replacing a file with an empty one trusted the listing's roles
  rather than the manifest, and one editor lock link hid every other file.
  Both now have tests.
- Review found that a stderr pipe would kill a tool that outlives the gallery
  with SIGPIPE on its next error message. The tool now writes its errors to
  an unlinked temporary file.
- `tests/gui_local_projects.py` types the same plan into a private headless
  Sway session through a virtual keyboard (`tests/wayland/keyboard-device.c`).
  It uses a stub `xdg-open` on `PATH`, scratch XDG folders and no D-Bus
  session, and checks the same on-disk results plus the logged launch failure.
  It needs a compositor and does not run in `cargo test`. Each step that
  changes files waits for its result on disk before the next keys: with fixed
  pauses alone, an fsync slowed by other disk writes let keys land while the
  dialog was busy, and the run failed.

## Issue #8 renderer compatibility

These probes used stock Arch Linux `linux-wallpaperengine-git r643.a0ddce58-2`
([upstream a0ddce58](https://github.com/Almamu/linux-wallpaperengine/commit/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe)),
glibc 2.44, headless Sway on Wayland, and Mesa with the Radeon render node.
All projects, textures, shaders, and sound inputs were generated locally.
The documented Windows behavior comes from the Wallpaper Engine designer
documentation. A Windows comparison run remains open.

| Probe | Observed on this renderer build |
| --- | --- |
| Scene baseline and custom shader | **Pass.** The empty scene held RGB `(32, 48, 64)`. A one-pass shader drew a rectangle with center RGB `(230, 166, 51)` on the same background. |
| Click and held drag on an image layer | **Unsupported for the tested SceneScript binding.** The log confirmed that its script module loaded. Wayland delivered a hover inside the image, an inside press/release, then a press inside, eight motion events reaching outside the image, and a final release. The image script logged no cursor callbacks and no `update` marker. In this build the [image script path](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Scripting/ScriptEngine.cpp#L568-L636) has no cursor event dispatch and [`cursorLeftDown`](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Scripting/InputObject.cpp#L30-L34) returns false. The separate text layer control did run its `update` callback and painted “SceneScript updates.” [Documented Windows cursor events](https://docs.wallpaperengine.io/en/scene/scenescript/reference/event/cursor.html). |
| Effect pass | **Pass at startup.** The same material gave center RGB `(51, 166, 230)` with the channel-swap effect enabled and `(230, 166, 51)` with it disabled. **Unverified after startup.** The scripted toggle left the effect visible, and its bound script never emitted the update marker needed to prove the visibility changed. [Documented Windows effects](https://docs.wallpaperengine.io/en/scene/effects/introduction.html). |
| SceneScript vectors | **Unsupported for the tested `Vec3.add` call.** The returned vector exposed its `x` component. Calling `add(1)` logged `[uninitialized]`. This matches the native vector method lookup and error reported in [upstream #732](https://github.com/Almamu/linux-wallpaperengine/issues/732). |
| Audio spectrum shader | **Pass for audio response.** The recorder opened the private null sink's monitor. Silence and the same tone with `--no-audio-processing` produced RGB `(0, 0, 64)`. **Unsupported for stereo separation in this probe.** Separate left-only and right-only tones both produced `(255, 255, 64)`. The [recorder requests mono](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Audio/Drivers/Recorders/PulseAudioPlaybackRecorder.cpp#L101-L111) and the [shader pass binds both channels to the same spectrum](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Render/Objects/Effects/CPass.cpp#L884-L890). [Documented Windows audio uniforms](https://docs.wallpaperengine.io/en/scene/shader/variables.html#audio). |
| Particle sprites and vortex | **Pass for the ordinary vortex.** The dots moved between captures, and `--disable-particles` removed them. **Unsupported for the tested audio-driven vortex.** With audio mode enabled, the dots stayed at the same location under the tone that activated the spectrum shader. In this build the [audio-mode vortex uses zero audio amplitude](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Render/Objects/CParticle.cpp#L1310-L1340). [Documented Windows vortex operator](https://docs.wallpaperengine.io/en/scene/particles/component/operator.html#vortex). |
| Web | **Startup failed on this package** with bundled CEF 135.0.17 and `close symbol missing` / `SIGTRAP`. The existing [issue #9 synthetic check](#issue-9-cef-web-startup-diagnostic-and-reproducer) establishes the startup result and its scene control. Web interaction and audio remain unverified on this build. [Upstream #628](https://github.com/Almamu/linux-wallpaperengine/issues/628). |

### Reproduce the scene probes

Generate the fixtures offline with Python 3. The generator takes a new
directory and writes only synthetic local assets.

```sh
python3 -I -B tests/test_renderer_compat_fixtures.py
python3 -I -B tests/renderer_compat_fixtures.py /private/test/fixtures
```

Run the stock renderer from a dedicated headless Sway compositor with a single
`640×480` output at scale 1, a private runtime, home and configuration, and
no access to the live session, Steam folders, audio devices or network.
Start a separate D-Bus session bus inside the test runtime and point
`DBUS_SESSION_BUS_ADDRESS` at its socket. Use `XDG_SESSION_TYPE=wayland`.
Wayland input needs Sway's virtual pointer support and a pointer client.
Use `grim` to capture frames after checking the renderer's environment in
`/proc/<pid>/environ`. The text control also needs an installed fallback
font at a path the renderer recognizes, such as
`/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf` in the test
namespace.

```sh
WAYLAND_DEBUG=client linux-wallpaperengine \
  --assets-dir /private/test/fixtures/assets \
  --screen-root HEADLESS-1 --bg /private/test/fixtures/pointer \
  --fps 30 --silent --noautomute --no-audio-processing
```

- Start a fresh renderer for each project directory named in the table. For
  `pointer`, watch for `PROBE` markers and `wl_pointer` events in the log.
  The tile spans about `x=200…440, y=160…320`. Move inside it, click at
  `(330,230)`, then drag from there to `(540,230)` and release. The
  repository's `tests/wayland/pointer-device.c` includes a drag command.
- For `effect-on`, `effect-off` and `effect-toggle`, compare the center
  pixels. Wait at least 60 frames before checking the toggle and require the
  bound script's log marker before interpreting it. Look for the standalone
  text update and vector method markers in the `text` and `vector` logs.
  For an eventual Windows vector control, move the input lookup into
  `init` or `update` because the Windows API exposes it in callbacks.
  [Documented Windows input properties](https://docs.wallpaperengine.io/en/scene/scenescript/reference/class/IInput.html).
- For `spectrum` and `audio-vortex`, use a private PipeWire PulseAudio
  server whose only and default sink is a null sink. Start with silence,
  then play an isolated 1 kHz tone on its left channel and separately on
  its right channel. Confirm the renderer records the sink's monitor and
  run both `spectrum` and `audio-vortex` without `--no-audio-processing`.
  Add `--no-audio-processing` to the disabled `spectrum` control.
  Capture several frames of `vortex` and `audio-vortex` and compare dot
  positions. Repeat the ordinary vortex with `--disable-particles` as the
  clear-background control.

### Gallery verification

The inspector uses the project's existing audio declaration and opens Wallpaper
playback. The dialog continues to probe the installed renderer's advertised
options. The GPUI regression checks that the shortcut appears only for
declared audio processing, opens the dialog on click or Enter without running
Apply, and restores focus after Escape. An isolated
headless Wayland run checked both 344 and 268 pixel inspector widths and the
dialog's available, unavailable, and failed-probe states with a stub renderer.

### Gallery notices

The inspector notes the cursor, mono audio and audio-vortex gaps above on the
scene wallpapers they affect. `wpe-gallery --renderer-gaps` prints the probe.
The button note rests on the tested commit's source, where `cursorLeftDown`
always returns false (linked in the table above).

- Offline Rust tests build synthetic renderers: a wrapper script, an ELF
  executable and a helper library with chosen strings, and a synthetic pacman
  database. The cursor gap holds only when `cursorLeftDown` is present and
  no documented cursor event is. Each event name, in either file, means
  fixed. Similar names such as `cursorUpdate` don't count. A missing anchor,
  an unreadable, missing or oversized file, or no renderer means unknown.
  Markers split across every read boundary are found.
- The tested-build gaps hold only when exactly one `linux-wallpaperengine*`
  package owns the helper library, its version is a VCS build
  `r<n>.<commit>-<rel>` of a tested commit (7 to 40 hex digits, prefix
  match), and the library is not newer than the install date. These are
  unknown: other commits, release versions, epochs, two owners, foreign
  owners, prefix-only paths, modified files, missing databases, databases
  past the entry limit, and malformed, conflicting or oversized `desc` files.
- Scene detection reads `scene.json` loose or from `scene.pkg`. It needs
  `export function <event>(`, or a `.cursorLeftDown` read, in a `script`
  value's code. Comments, string and template literals, other keys, unexported
  functions, longer names and broken JSON don't count. Regex literals are read
  as code, so a quote inside one spoils only its line. A library scan sets
  `cursor_events` and `cursor_button` only for matching scenes.
- A GPUI test opens each of four wallpapers under four probe results: none
  confirmed, cursor only, tested build only, and both. A handler scene, a
  web wallpaper declaring audio and handlers, a button scene and a plain
  scene show exactly the expected rows, notes and general audio hint, and
  diagnostics stay clear.
- On the host's stock package `linux-wallpaperengine-git r643.a0ddce58-2`,
  `--renderer-gaps` reported `cursor_events: true` and
  `tested_build: "r643.a0ddce58-2"`. The probe only read the renderer files
  and the package database.
- In a private headless Sway at 1280 × 1100, the real gallery showed the
  synthetic pointer scene with **Pointer reactive** and the cursor note, and
  the synthetic spectrum scene with the mono and swirl note in place of the
  general audio hint. Neither changed the header diagnostics.

To mark another build as affected after re-running the audio probes and
checking `cursorLeftDown` on it, add its commit to `TESTED_AFFECTED_COMMITS`
in `src/renderer/capabilities.rs` and record the result here. A build that
fixes them needs no change, because only listed commits show the notes.

## Steam Workshop browser handoff (#2)

The GPUI tests use synthetic installed items to check the browser destinations,
keyboard focus and activation, and the local selection gate. Enter on a focused
Workshop button leaves Apply untouched. Escape returns focus to the gallery.

A private headless Sway run at 1280 × 920 and 900 × 770 used synthetic
wallpapers, a stub browser opener and the Mesa Radeon render device. Pointer
activation and both keyboard shortcuts sent the expected HTTPS URLs. Startup,
selection, an out-of-range ID and an item hidden by search produced no browser
requests. The empty library kept its browse action, and Ctrl+R discovered
synthetic files added after startup. The run used fixtures throughout, with
isolated display, network and audio state.

### Steam download record and Open in Steam (#2)

- Offline Rust tests parse synthetic `appworkshop_431960.acf` records. They
  cover installed and waiting items, a new manifest without a newer time, a
  newer time with the same manifest, details older than the installed copy,
  zero or missing manifests, partial, empty, truncated, unbalanced and
  unterminated records, another app's record, 100,000 balanced nested blocks
  refused by the depth limit without recursion, oversized files and tokens,
  invalid IDs, times and manifests, conflicting duplicates, escapes, comments,
  key case, symlinks and a FIFO. A sentinel account ID in the `subscribedby`
  field never appears in parsed data, errors or `--scan` output. A
  four-library scan takes each item's dates only from its own library's
  record, even when an earlier library has a record but no content folder, and
  falls back to file times without one.
- GPUI tests show the Steam row only with a record, and reach and activate
  **Open in Steam** by keyboard, which hands off
  `steam://openurl/https://steamcommunity.com/sharedfiles/filedetails/?id=…`.
- In a private headless Sway at 1280 × 800 and 1280 × 1100, the real gallery
  read a synthetic Steam library and record. The inspector showed Updated
  2023-11-14 from the record, **Update waiting** and its Refresh hint.
  Shift+Tab focused **Open in Steam**, and Enter sent the `steam://openurl`
  URL to a stub opener. The sandbox had no network and a private D-Bus, so
  the real Steam client was not opened; confirming that it shows the page
  with Subscribe and rating controls needs a signed-in Steam.

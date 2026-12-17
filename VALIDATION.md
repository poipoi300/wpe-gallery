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

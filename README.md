# WPE Gallery

A native Rust desktop gallery built with [GPUI Kit](https://github.com/longbridge/gpui-kit) for installed
Wallpaper Engine Workshop wallpapers. On Linux, apply a wallpaper to a display
through [linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine).

WPE Gallery is independent of Wallpaper Engine and Valve. It does not include
wallpapers or renderer assets. You need a licensed Steam installation of
Wallpaper Engine (app 431960), its assets, and downloaded Workshop items.

## What works

- Discover Steam libraries from libraryfolders.vdf, including additional drives.
- Virtualized gallery with local titles, types, content ratings, resolutions, sizes, dates, tags, descriptions and property counts.
- Local search across titles, descriptions, Workshop IDs and tags; disjunctive filters for type, content rating, resolution and tags; deterministic sorting by title, date added, date updated and file size.
- Persistent favourites and named collections with atomic locked writes, live library refresh without reopening, and skipped-project diagnostics.
- JPEG/PNG/WebP thumbnails; selected GIF animation.
- Wayland outputs with display identities (make, model, serial) and native resolutions, with niri JSON fallback; X11 RandR outputs with EDID identities.
- Persistent independent output assignments; one renderer process for all outputs.
- Atomic configuration writes; seamless renderer swap through a systemd reload.
- Saved playlists, synchronized rotation, daily profile schedules and niri application rules.

The library opens directly on the grid with a browsing bar for search, scope (All wallpapers, Favourites and named collections), Filters, Sort, Refresh and diagnostics when skipped folders, collections errors, or renderer compatibility warnings occur. Drag the divider to resize the inspector.
Its display menu sets the Apply target. The pearl outline marks the wallpaper
being inspected, the pearl star marks favourites, and the **On** badge marks the target display’s saved assignment.
The gear controls thumbnail size, artwork edge lighting, Safe only and review
reloads. Gallery appearance, sidebar width and sort order are saved in
`$XDG_CONFIG_HOME/wpe-gallery/preferences.json` (normally
`~/.config/wpe-gallery/preferences.json` on Linux). Favourites and named collections are saved in
`$XDG_CONFIG_HOME/wpe-gallery/collections.json` (retaining IDs of temporarily uninstalled items and never overwriting an unreadable file).

The gallery browses installed files offline. **Browse Steam Workshop** (Alt+W)
opens Wallpaper Engine’s Workshop in your browser for search, pages, and
previews. **Open Workshop page** (Alt+Shift+W) opens the selected installed
item’s page in your browser, and **Open in Steam** opens the same page in the
Steam app. Use Steam for subscriptions, downloads, updates and voting where
available. After Steam finishes downloading, use **Refresh** (Ctrl+R) to
rescan installed files.

The inspector’s Updated date is when the installed version was published on
the Workshop, read from Steam’s local download record
(`steamapps/workshop/appworkshop_431960.acf` in the item’s library). Its Steam
row says **Downloaded**, or **Update waiting** when the record lists a newer
version than the installed one. Without a record, Updated falls back to the
files’ times and the Steam row is hidden. The gallery keeps only that date and
the waiting flag from the record, never the account that subscribed, and makes
no network requests itself.

In-app discovery, Workshop ratings, authors and account actions remain
tracked in
[#2](https://github.com/poipoi300/wpe-gallery/issues/2).
[Workshop search](https://partner.steamgames.com/doc/webapi/IPublishedFileService#QueryFiles)
requires a user Web API key. The
[keyless item lookup](https://partner.steamgames.com/doc/webapi/ISteamRemoteStorage#GetPublishedFileDetails)
accepts known IDs. Its public reference covers request parameters, so the
response fields for author and update metadata still need verification. The
[Steamworks SDK](https://partner.steamgames.com/doc/sdk/api)
requires an initialized Steam application context for
[subscription, download state and voting](https://partner.steamgames.com/doc/api/ISteamUGC).
See the [issue tracker](https://github.com/poipoi300/wpe-gallery/issues).

## Local projects

On Linux, open **Local projects…** from the gear or press **Ctrl+Shift+J**.
Enter the full path to a PNG, JPEG, WebP, GIF, MP4 or WebM file and choose
**Create from image or video**, or enter an image, scene, video or web project
folder containing `project.json` and choose **Import project folder**. Select a
folder containing the files you want to copy. Imports keep the folder layout,
leave the source intact, and detach its Workshop ID and URL. Drafts live in
`$XDG_DATA_HOME/wpe-gallery/projects` (normally
`~/.local/share/wpe-gallery/projects`).

**Create web project** starts a draft from a minimal template: an
`index.html` with inline styles and a content security policy that blocks
network requests, plus a `project.json` that names it. It validates and
exports as is, so edit the page in your own tools and refresh.

Use **Save metadata** to keep title and description changes. **Open folder**
opens the draft's managed folder in your external editor, and **Copy folder
path** copies its location. After editing the files there, choose **Refresh
from disk**.

**Files** lists every file in the selected draft with its type and size. Tags
mark the main file, the preview, and files that may not be referenced. Select
a file to **Open file** in the external editor, **Set as preview** (PNG, JPEG,
WebP or GIF), or **Remove** it. Remove asks for confirmation, then permanently
deletes the file from the draft folder (Escape cancels). The main file cannot be removed, and removing the preview
also clears the preview from `project.json`. Enter a full path under **File to
add or replace with** to **Add file** (copied into the draft's top folder
under its own name) or **Replace selected** (the new file must have the same
extension). Copies leave the source intact. A file that changed on disk since
the list was read is refused until you refresh. Links, special files and
non-portable names, such as an editor's lock link, are listed as problems
under the files. They block validation and export until you remove them in
your own tools.

**Validate files** checks the manifest, the main file and optional preview it
names, and the folder structure. It then reports files that may be
unreferenced. For image and video drafts, that is every file other than the
main file and preview. For web drafts, a file counts as used if its name, or
its percent-encoded name, appears in an HTML, CSS, JavaScript or JSON file of
the draft other than `project.json`. If those text files exceed 4 MiB each or
64 MiB together, the check is skipped. Scenes keep references inside packages and use texture names
without extensions, so they are not judged. Unreferenced files are a hint
only: they are still exported. **Export copy** repeats the checks and creates
a separate folder in `$XDG_DATA_HOME/wpe-gallery/exports`. Links and special
files are rejected. Folders can contain up to 20,000 entries and 8 GiB of
assets. The separate manifest limit is 4 MiB. Folder operations stay anchored
to Linux directory descriptors. Copies are committed with `renameat2`, so they
never overwrite an existing folder or file.

### External editor

Open folder and Open file run the command saved under **Editor command** at
the bottom of the dialog. The command is also the `editor_command` setting in
`preferences.json` and defaults to `xdg-open`, which uses your desktop's
default application for each file type (a file manager for folders). The
command runs directly, never through a shell. Spaces separate arguments, and
single quotes, double quotes and backslashes group them as in a POSIX shell.
`$HOME`, `~` and wildcards stay as written. The folder or file is always added
as the last argument, so standalone desktop-entry codes such as `%f` are
refused. Use a
program name found on `PATH` or a full path, for example `code --new-window`
or `'/opt/My Editor/editor' --reuse-window`. The tool starts from `/` in its
own process group. If it cannot be started, or exits with an error within two
seconds, the dialog shows the reason and the end of its error output. Its
error output goes to an unlinked temporary file rather than a pipe, so a tool
that outlives the gallery is not affected when the gallery exits. The file
lives in `$TMPDIR` until the tool exits, so a tool that runs for a long time
and keeps writing errors keeps growing it.
xdg-open's exit codes are translated (status 3, for example, means no
application handles that file type). A tool that keeps running is left alone.

Validation is structural. Draft assets are copied as files and never previewed
or run by the gallery. Image drafts contain a local manifest and the source
image. Wallpaper Engine's image authoring uses scene projects. Packed scenes
can be copied, but editable scene source depends on the original project.
Scene authoring (an external or built-in editor is still to be decided),
verified editor compatibility, and Workshop publishing remain tracked in
[issue #7](https://github.com/poipoi300/wpe-gallery/issues/7).
See [Wallpaper Engine's scene editor](https://docs.wallpaperengine.io/en/scene/overview.html)
and its [guide to editing packed scenes](https://help.wallpaperengine.io/en/functionality/editingwallpapers.html).

## Wallpaper properties

Open a scene wallpaper to edit its supported controls in the inspector.
Colors accept RGB or RGBA hex and normalized decimal values. Sliders have
step buttons, and file inputs
accept absolute paths to local files. The gallery checks chosen files when
applying. Manifest file defaults are labels only in the editor.
Press **F6** to focus the property controls, **Tab** to move between controls
and **Escape**, or **Enter** in a text field, to return to the gallery.

**Save properties** remembers the wallpaper's choices for later. **Apply**
saves the choices and then requests the new assignment. If the renderer
rejects Apply, the saved choices remain available for editing. Use **Reset** or
**Reset all**, then save or apply, to restore the wallpaper's defaults.
Saved preferences live in `$XDG_CONFIG_HOME/wpe-gallery/properties.json`.
The launcher reads the values saved with each display's assignment, so edits
that have only been saved in the gallery take effect after Apply.

The current renderer shares its property flags across the whole process.
When a wallpaper is already assigned to several connected displays, Apply
updates its properties on those displays together. When wallpapers share a
key, Apply requires compatible control types and matching effective values. Reset the override to use the wallpaper's default or choose
wallpapers with compatible values. Displays without an identity use their
connector as the output key. Distinct per-display overrides need renderer support. Web and video wallpaper property editing is unavailable.

## Build and run

Install a current stable Rust toolchain. On Arch Linux, build prerequisites are:

```sh
sudo pacman -S --needed base-devel rustup clang cmake pkgconf   wayland libxkbcommon libx11 libxcb libxrandr libxi libxcursor   fontconfig freetype2 vulkan-icd-loader
rustup default stable
git clone https://github.com/poipoi300/wpe-gallery.git
cd wpe-gallery
cargo build --release --locked
./target/release/wpe-gallery
```

A Vulkan-capable graphics driver is required by GPUI on Linux. Install
linux-wallpaperengine separately; a package providing that name is sufficient.

Left/Right select the previous/next wallpaper, Up/Down the one in the row
above/below; the selected tile is kept in view.
With the grid focused, Tab cycles the target output and Enter applies; Shift+Tab moves to the controls. On a focused button or checkbox, Enter or Space activates it, Tab moves to the next control, and Escape returns to the grid. On a focused menu or popover trigger, Enter or Space opens it, and Down opens a menu too; a menu opened this way has its first item selected. Choosing with Enter or closing with Escape returns focus to the trigger, or, after a menu or popover opened with the mouse, to where focus was before it opened. Ctrl+F focuses search (Enter returns to the grid; Escape clears search, then returns to the grid), Ctrl+D toggles favourite on the selected wallpaper, Ctrl+R refreshes the library, and Ctrl+Q quits. The browsing bar, display menu, wallpaper tiles, inspector controls and Apply button provide the same actions by pointer.

Diagnostics:

```sh
wpe-gallery --scan                    # JSON library, metadata, warnings, outputs
wpe-gallery --select 1234567890       # initially select an installed Workshop ID
wpe-gallery --diagnose-renderer       # read-only ELF linkage check for CEF web startup (#9)
wpe-gallery --renderer-gaps           # read-only check for renderer gaps the inspector explains (#8)
wpe-gallery --audio-status            # JSON live audio state of the running wallpaper (Linux)
WPE_GALLERY_LOG=info wpe-gallery      # GPUI/renderer log (default: warn) on stderr
```

Linux is the tested platform. Platform-independent library and UI code use GPUI's
macOS/Windows backends, but those builds are not yet validated. Apply is a trait
with a Linux implementation; other platforms report that Apply is unsupported.
Output enumeration and Apply support Wayland and X11 sessions; macOS and Windows are not implemented yet.

## Touch gallery

`wpe-gallery-mobile` is an optional single-window, touch-first Wayland binary in this repository. It shares library metadata parsing, Steam Workshop download records (`workshop_state`), property definitions, browsing, and tree safety checks with the desktop binary while keeping its own assignment state under `$XDG_DATA_HOME/wpe-gallery/phone`.

```sh
cargo build --release --locked --features mobile --bin wpe-gallery-mobile
./target/release/wpe-gallery-mobile
```

A plain `cargo build --release --locked` still builds only the desktop `wpe-gallery` binary and requires no mobile helper packages.

What the touch binary provides:

- **Touch browsing and search:** single-finger scroll with momentum, touch-friendly controls, favourites, filtering, and Wayland `text-input-v3` virtual keyboard activation when search is focused.
- **Display-driven geometry:** preview framing, pan/pinch crop bounds, motion preview dimensions, and applied output sizes come from the active display and scale factor rather than fixed dimensions.
- **Independent Home and Lock choices:** browse, preview still or opt-in motion frames, edit scene properties, crop for portrait or landscape screens, and assign to Home, Lock, or Both.
- **Built-in Steam Workshop watching:** reads completed Workshop items in place from Steam's `steamapps/workshop/content/431960` using `appworkshop_431960.acf` (verifying installed manifest, byte size, and regular-file tree safety) and watches Workshop index, content, `downloads`/`downloading`, and local project directories with Linux `inotify` without idle polling. Incomplete or staged downloads stay hidden until complete; unsupported desktop-only items (such as web wallpapers) appear as unsupported without being executed; removals and same-ID edits refresh live.

### Optional mobile helpers

`wpe-gallery-mobile` delegates wallpaper rendering, session assignment, and optional PC sync to two external commands on `PATH`:

- **`nx-wall`** (renderer and wallpaper controller):
  - `nx-wall preview --uncropped` — reads selection JSON on stdin (`project`, `fps`, `x`, `y`, `zoom`, `properties`) and writes an uncropped PNG preview to stdout.
  - `nx-wall motion --size WIDTHxHEIGHT` — reads one line of selection JSON on stdin, then renders one opaque top-down BGRA frame per `R` byte written to stdin.
  - `nx-wall set home|lock|both` — reads selection JSON plus `width` and `height` on stdin and applies it. Exit codes: `0` complete, `3` saved (Plasma wallpaper plugin still needs to be selected), `4` saved (lock screen image still needs to be configured), `5` both actions still needed; any other non-zero exit reports an apply failure.
  - When `nx-wall` is absent, browsing, search, and favourites remain usable; opening a preview shows `Install nx-wall to preview and set wallpapers.` and applying shows `Install nx-wall to set wallpapers.`.
- **`nx-wall-sync`** (optional Steam launcher and paired-PC transfer helper):
  - Invoked with subcommands `status`, `configure`, `open-steam`, `pair`, `trust`, `forget`, `refresh`, `select`, `sync`, `pause`, `resume`, and `remove` using JSON on stdin/stdout.
  - When `nx-wall-sync` is absent, built-in Steam Workshop watching still works and the Sync screen shows `Install nx-wall-sync to connect Steam or a PC.`.

### Untested on physical mobile hardware

Touch gestures, virtual keyboard input, dynamic display/scale changes, partial-apply status banners, motion preview, and live Steam Workshop updates have been verified in isolated headless Wayland sessions with software Vulkan (including Khronos validation). On-device GPU frame times, hardware Vulkan presentation, and real touchscreen ergonomics have not yet been tested on physical mobile hardware.

## Linux renderer integration

The app expects a user unit named `linux-wallpaperengine.service`.
If you already manage that unit, adapt its launcher to the config below.
Otherwise the optional integration files provide a working starting point:

```sh
install -Dm755 integration/wallpaperengine-start ~/.local/bin/wallpaperengine-start
install -Dm644 integration/linux-wallpaperengine.service   ~/.config/systemd/user/linux-wallpaperengine.service
mkdir -p ~/.config/linux-wallpaperengine
printf 'WPE_FPS=60\nWPE_BG=YOUR_WORKSHOP_ID\n' >   ~/.config/linux-wallpaperengine/wallpaper.env
systemctl --user daemon-reload
systemctl --user enable --now linux-wallpaperengine.service
```

The sample unit is tied to `niri.service`; on other desktop environments adjust
its PartOf/After/WantedBy to your graphical session. Export Wayland session
variables to your systemd user manager using your desktop's session setup.
The launcher requires the dedicated /usr/bin/wpe-gallery-launch helper (built alongside the GUI) and the renderer at /usr/bin/linux-wallpaperengine. Install both release binaries before enabling the unit. Before upgrading from 0.1, a missing helper fails closed and does not open a GUI.

Apply writes `$XDG_CONFIG_HOME/linux-wallpaperengine/assignments.json`
(default `~/.config/linux-wallpaperengine/assignments.json`):

```json
{
  "version": 1,
  "displays": {
    "Acme Corporation Vista 34 AC1234567": {"wallpaper_id": "1234567890", "properties": {}}
  },
  "outputs": {
    "HDMI-A-1": {"wallpaper_id": "2345678901", "properties": {}}
  }
}
```

`displays` keys a display by its identity, `make model serial` as niri names outputs (the
serial comes from niri; other compositors give `make model`), so its wallpaper follows it when
the compositor renumbers its connector (`DP-3` becoming `DP-6` after a reboot or a cable move).
`outputs` keys by connector name: displays that report no make and model, two identical
displays without serials, and every display in files from older versions. The two maps never
mix: an identity only matches a display reporting it, and a connector entry only the output on
that connector, so a virtual output named like a display cannot take its wallpaper. An output
uses its `displays` entry first, else its connector entry, and Apply to a display with an
identity replaces its connector entry.

Only reviewed-safe, hash-matching items can be applied. In Independent mode,
Apply changes the selected output and preserves the other assignments. See
[Wallpaper properties](#wallpaper-properties) for shared overrides.
The file is written to a temporary file in the same directory, synced and renamed.
Malformed or future-version configurations produce an error rather than being
overwritten. Run one app instance when editing assignments.

The launcher finds each enabled output's entry and its current connector, skips entries whose display is not connected, verifies every selected item and passes its absolute verified directory, avoiding a different Steam library being resolved by the renderer. It sorts connector names and constructs one argument array:

```text
linux-wallpaperengine --silent --fps WPE_FPS --fullscreen-pause-only-active --fullscreen-pause-ignore-appid io.github.poipoi300.wpe-gallery --scaling fill --screen-root DP-1 --bg /verified/SteamLibrary/steamapps/workshop/content/431960/1234567890 --scaling fill --screen-root HDMI-A-1 --bg /verified/SteamLibrary/steamapps/workshop/content/431960/2345678901 --scaling fill
```

This is the default playback configuration. It preserves `WPE_FPS` (30 when
unset), requests mute with `--silent` and pauses when an active app is fullscreen
on supported Wayland compositors. Older renderers can still play video sound with
`--silent`. The renderer ignores a fullscreen gallery window so applying
wallpapers from it does not stall swaps.
Non-runnable Workshop items (such as Wallpaper Engine presets without a `type` or `file` in `project.json`) are hidden from the default `Safe only` grid and refused by both Apply and the launcher.
Before assignments.json exists, WPE_BG and WPE_OUTPUT (a display identity or connector name) from wallpaper.env retain
their single-display behavior, subject to the same whitelist checks; unset WPE_OUTPUT uses the first active Wayland output (niri fallback). Remove assignments.json to return to that mode.
### Display modes and profiles

The display menu refreshes as outputs connect or disconnect. If a selected
display disappears, select another target or wait for it to return.

- **Independent** lets each display have its own wallpaper.
- **Clone across connected displays** applies the same wallpaper separately to
  every display in the group using the renderer's `--screen-root` option.
- **Span across connected displays** uses one canvas across the group when the
  installed renderer advertises `--screen-span`.

Choose a mode and apply a wallpaper to save the group and its membership.
**Restore independent assignments** brings back the saved individual wallpapers.
If a group member disconnects, the launcher tries the verified independent
assignments and restores the group when all members are available. Newly
connected displays do not join a saved group automatically. Outputs with a
unique serial reported by niri keep their group membership across connector
renames. Other group members are tied to the selected connector.

**Save display profile** stores the current layout, independent assignments,
and wallpaper properties in `display-profiles.json` alongside `assignments.json`.
Use **Restore profile** in the display menu to apply a saved profile. Outputs
outside the profile keep their assignments. A missing group member leaves the
current layout in place. When no saved assignment has a connected display, the
launcher waits for one to return. These display modes and Apply work on Linux Wayland and X11.

### X11 sessions

When `XDG_SESSION_TYPE` is `x11`, the gallery and launcher list RandR outputs
instead of Wayland ones, the same way the renderer chooses its X11 driver. An
output counts when it is connected and drives a CRTC; its connector is the
RandR output name (`xrandr` shows the same names). The systemd user manager
needs the session's `DISPLAY`, `XAUTHORITY` and `XDG_SESSION_TYPE`, for example
`systemctl --user import-environment DISPLAY XAUTHORITY XDG_SESSION_TYPE` in
your session startup. Adjust the sample unit's `PartOf`/`After`/`WantedBy` to your
session. If the service and the gallery run in different sessions, Apply says
which variables to import.

Display identities come from each output's EDID: the make is its PNP vendor ID
(such as `DEL`), so X11 identities differ from niri's and assignments keyed by a
display do not carry between Wayland and X11 sessions. Outputs without an EDID
or serial use their connector name.

On X11 the renderer paints the root window's background. It reads the output
layout once at start, so the launcher restarts it when an output connects,
disconnects, moves or changes mode, and the root shows black while the new
renderer loads. Desktop environments that draw their own desktop window over
the root (GNOME, Plasma, Xfce with xfdesktop) hide the wallpaper; use a window
manager that leaves the root visible. While a replacement starts, compositors
that read `_XROOTPMAP_ID` may alternate between the two renderers. If the
replacement fails, the launcher points the root back at the previous renderer.
Apply needs a local `DISPLAY`; groups and Apply validation are refused over TCP.
Fullscreen pause does not work on X11 with renderer r643: its X11 fullscreen
detector [passes the GLFW window handle as an X window](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Render/Drivers/Detectors/X11FullScreenDetector.cpp#L66),
so it never sees a fullscreen app.

The launcher checks assignment overrides against each project's declarations
before starting the shared renderer. See [Wallpaper properties](#wallpaper-properties).
Inspect `journalctl --user -u linux-wallpaperengine.service` for renderer failures.

### Playlists and schedules

Open **Playlists and schedules…** from the gear or press **Ctrl+Shift+L**.
Select a wallpaper in the gallery, then use **Add selected wallpaper** in the
playlist. Move entries into order or choose **Shuffle**. Each shuffle cycle
uses every eligible entry once and avoids repeating a wallpaper at the cycle
boundary when another entry is available. Rotation uses saved scene properties.

Choose an interval (10 seconds to 24 hours) and the display target.
**Selected display** captures the selected independent display at Start.
**Synchronized** captures all connected independent displays or the members of
the current Clone or Span group. One verified Apply updates the captured set.
Restart automation to capture a changed set of independent displays. For Clone
or Span, reconnect the missing member or apply the intended layout first.

Schedule saved display profiles at local times using **Schedules**. At Start
the most recent daily entry applies, including entries from the previous day,
unless an application rule is active.
After each scheduled profile applies, a selected playlist waits its full
interval before rotating again. In **Application rules**, an exact niri app ID
holds its profile while the application is focused. When focus leaves, the
latest scheduled profile applies or the playlist rotates to its next entry.
If neither is configured, the last applied profile stays. Other compositors
skip application rules. You can find an app ID with `niri msg windows`.

**Save settings** writes `playlists.json` alongside `assignments.json`. Saving
changes stops the current session. **Start automation** opts in until you stop
it, Apply or Restore manually, close the gallery, or encounter a failed Apply.
Stop cancels queued and staged transitions. A transition already committing can
finish. Playlists skip uninstalled, unsupported and unverified entries. Enable
automation again after fixing any reported error.

With gallery focus, **Ctrl+Shift+N** advances the running playlist unless a
matching app is holding a profile. **Ctrl+Shift+O** manually restores the chosen
shortcut profile and stops automation.

### Wallpaper playback

Open **Wallpaper playback…** from the gallery settings gear, or press
<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd>. Settings are saved to
`$XDG_CONFIG_HOME/linux-wallpaperengine/playback.json` for all outputs. The
verified launcher reads them on the next Apply or renderer start.

| Setting | Renderer behavior |
| --- | --- |
| Frame limit | `--fps`. A saved limit of 1–1000 overrides `WPE_FPS`. Leave it blank to inherit `WPE_FPS`, or 30 when unset. |
| Video decoding | `--hwdec`. Automatic leaves the renderer default (`auto`). NVIDIA uses `nvdec-copy` and Software uses `no`. It affects video wallpapers only. |
| Scene particles | `--disable-particles` skips particles in scene wallpapers. |
| Pointer interaction | Off passes `--disable-mouse`: wallpapers get no pointer movement or clicks, and effects that follow the pointer settle in a corner. Off also passes `--disable-parallax`, because the renderer would otherwise shift scenes with camera parallax toward that corner, so it needs a renderer with both options. While it is on, a wallpaper only sees the pointer over uncovered desktop. |
| Parallax | Off passes `--disable-parallax`, which stops camera parallax even in scenes that turn it on. It stays off while pointer interaction is off. |
| Fullscreen apps | `--no-fullscreen-pause` keeps playback running. The default pauses for active fullscreen apps when the compositor supports fullscreen detection and excludes the gallery. A pause stops the renderer on all displays. |
| Ignore fullscreen apps | One `--fullscreen-pause-ignore-appid` per entry, up to 16. The renderer ignores a fullscreen window whose app ID contains an entry, ignoring case. Entries are 2–64 ASCII characters without spaces or commas and cannot start with `-`. The gallery is always ignored. Unused while fullscreen apps keep playing. |
| Scene and video volume | Zero uses `--silent`. A nonzero percent maps to the renderer's `--volume` scale. Renderer automute still applies, and audio from the old and new renderer can overlap during a swap. Web wallpaper volume is outside this control. Video mute needs a renderer with the [video mute fix](https://github.com/Almamu/linux-wallpaperengine/commit/ab76bc0264bbce961bc208d74b0921d319a80782). |
| Other apps’ sound | `--noautomute` keeps wallpaper sound while other apps play audio. By default the renderer mutes the wallpaper while another app has an audio stream above 0% volume, including a paused or muted one ([renderer source](https://github.com/Almamu/linux-wallpaperengine/blob/a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe/src/WallpaperEngine/Audio/Drivers/Detectors/PulseAudioPlayingDetector.cpp#L29-L32)). Applies only with a volume above 0. |
| Audio processing | `--no-audio-processing` turns off reactions to system playback. When enabled, compatible wallpapers use the renderer's automatic audio source. The inspector shows when the wallpaper declares audio processing support. |

For a wallpaper that declares audio processing, the inspector's **Wallpaper
playback…** button opens the shared settings. Actual audio response depends on
the renderer and the wallpaper. See the [renderer compatibility probes](VALIDATION.md#issue-8-renderer-compatibility)
for version-specific scene, input, audio, and web results.

The dialog checks options advertised by the installed renderer. The launcher
checks again before starting a renderer with saved overrides and logs each
unsupported override it falls back from. An unreadable or incompatible playback
file also uses the defaults and is preserved for repair. Settings are saved as
version 2; version 1 files are read and upgraded on the next save, and older
galleries leave a version 2 file untouched. Pointer interaction and Parallax
are saved only when off. A launcher from before these options reads such a file
as unsupported and uses all defaults, so restart the wallpaper service after
upgrading before turning them off. The argument preview prints proposed
flags without invoking the renderer.

The installed renderer has no control channel for live pause, resume or stop,
and no battery, focus-loss or audio source options, so the gallery does not
offer them.

**Check live audio…** in the playback dialog reports what the running
wallpaper's sound is doing now. It lists each renderer, or both while one
replaces the other, with each audio output, its device, system volume and
mute, and whether it is playing sound now. It also lists the source that
audio processing records, and the volume, automute and audio processing
settings the renderer started with.
For a silent wallpaper it gives the first cause it finds: muted in the
system mixer, started muted, system volume 0, a paused stream, or another app's
stream under the renderer's automute rule. A fullscreen window can also mute
the renderer, which the audio server cannot show. The check reads `pactl` and
samples each renderer stream for half a second with `parec`, from the
PulseAudio command-line tools, which also work with PipeWire. It never changes
routing or volume. If the wallpaper isn't running, the tools are missing, or
no audio server answers, it says which. `wpe-gallery --audio-status` prints
the same report as JSON.

### Web wallpaper CEF startup note

Some `linux-wallpaperengine` builds (such as Arch Linux `linux-wallpaperengine-git`
`r643.a0ddce58-2` with glibc 2.44) link `libc.so.6` directly in the executable while
pulling their bundled `libcef.so` in one level later through
`liblinux-wallpaperengine-lib.so`. Under glibc's breadth-first symbol search order,
CEF's `dlsym(RTLD_NEXT, "close")` check during `CefInitialize` fails with
`close symbol missing` and traps with `SIGTRAP` (status 133). A separate system CEF
package is not involved because the renderer loads its own bundled `libcef.so`.
Upstream tracks this link-order defect in
[Almamu/linux-wallpaperengine#628](https://github.com/Almamu/linux-wallpaperengine/issues/628)
(see also [CEF #4066](https://github.com/chromiumembedded/cef/issues/4066)).

- **Safe guidance:** Scene and video wallpapers do not initialize CEF and are
  unaffected. Wait for an upstream link-order fix; do **not** disable the browser
  sandbox or set global `LD_PRELOAD` / loader overrides.
- **Diagnostics:** Run `wpe-gallery --diagnose-renderer` (read-only ELF inspection,
  no execution) to check your installed renderer binary. When this linkage order is
  detected and your library includes web wallpapers, the gallery surfaces a
  compatibility notice in the inspector and diagnostics popover, and the supervisor
  enriches `SIGTRAP` failures with the same guidance while keeping the previous
  wallpaper active.
- **Isolated synthetic reproducer:** `python3 -I tests/cef_startup_repro.py --static-only`
  runs the read-only check; `--isolated-run <headless-env.json>` runs the unmodified
  renderer on synthetic local web and scene fixtures under a private headless Sway +
  Xwayland session (never touches Steam, Workshop items, or live services).
- **Remaining scope:** Synthetic local checks do not validate specific Steam Workshop
  items (such as `1589757429`), NVIDIA/niri sessions, or live systemd units; those
  remain tracked under issue `#9`.

### Renderer gap notices

The inspector explains confirmed linux-wallpaperengine gaps on scene
wallpapers they affect, instead of working around them:

- **Pointer reactive** scenes have scripts that export a SceneScript cursor
  handler such as `cursorClick`, or read the button state
  `input.cursorLeftDown`; comments and strings don't count.
  - Handler scenes note that the renderer doesn't send clicks or pointer
    movement to those scripts. The gallery shows this while the renderer's
    files name `cursorLeftDown` but none of the documented cursor events, so
    a renderer that adds them drops the note.
  - Button scenes note that the renderer never reports a pressed button,
    which only a tested build below shows.
- **Audio reactive** scenes note that the renderer captures sound in mono and
  that particles set to swirl with sound stay still.

Nothing in the renderer's files shows the button, mono or swirl gaps. Those
notes appear only for a pacman package built from a commit where they were
found (currently `a0ddce58`), and only while its library is unchanged since
install. Any other build gets no note, or the general audio hint, until it is
re-tested. Web wallpapers get neither note, because their input and audio
were not tested. `wpe-gallery --renderer-gaps` prints which gaps the probe
confirmed. It reads the renderer's files and the package database without
running anything.

### Seamless swap

`wpe-gallery-launch` stays the unit's main process and supervises the renderer.
Apply runs `systemctl --user reload-or-restart linux-wallpaperengine.service`;
with the sample unit's `ExecReload`, SIGHUP makes the launcher re-verify every
assignment, start a second renderer, and kill the old one only after the new
one has presented frames. niri and wlroots stack the newer layer surface on top,
so every output goes straight from the old wallpaper to the new one, with no bare
background in between. Readiness is the renderer's own `--screenshot` file in a
private temporary directory; after 15 s without it (for example, paused behind a
fullscreen window) an ordinary launch can replace the renderer without a
screenshot. An interactive Apply or a grouped launch requires the readiness
screenshot before replacing the old renderer. Apply stages the requested
configuration in its private runtime request. The launcher checks the same
output instances before launch and promotion, then saves the new
assignments before replacing the current renderer. `last-safe-assignments.json`
is updated only once the new renderer is promoted, so a crashing replacement never
poisons the fallback. The supervisor publishes reload state in
`$XDG_RUNTIME_DIR/wpe-gallery/supervisor.json` and retains the terminal result
for the active Apply request so Apply stays in `Applying…` until the launcher
reports readiness for the requested assignments. A failed Apply leaves the
saved assignments in place and reports the error. A replacement that exits
before presenting leaves the current renderer running and is logged; a reload in
which no assignment verifies stops the renderer, as a restart would. Units without
`ExecReload` are restarted. The reload needs wpe-gallery 0.2.5 or newer; with
an older exec-style launcher the renderer exits on SIGHUP and the unit restarts
it, with the old gap.
`wallpaper.env` is read when the unit starts, so restart the unit after
editing it. Video wallpapers draw black until their first
decoded frame (about 0.6 s), which the swap cannot hide because the new surface
is on top.

## Preview resource budget

Only virtualized visible rows request thumbnails. One thumbnail worker and one
selected-preview worker cap concurrent decodes at two. Changing selection cancels
the previous request; cancelled GIF work stops between frames. Static grid tiles
do not animate. The selected GIF advances only while the gallery window is
active and the preview is at least partly visible in the inspector. It holds
its current frame when paused and resumes with that frame's full delay. The
**Preview motion** preference in Gallery settings can keep previews still.
<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>M</kbd> toggles it from the gallery.

Grid thumbnails use the tile width in display pixels, rounded up in 128-pixel steps
to a maximum of 1024×576. The grid center-crops before downsampling and preserves
native detail in smaller sources. Selected previews fit 480×270, GIFs use at most 48 frames at
at most about 15 fps, and files over 32 MiB are rejected. GIF source dimensions
are capped at 16 megapixels; image decoder allocation limits also apply.
The thumbnail LRU scales with viewport capacity plus in-flight headroom.
There are no library polling timers or decode loops while idle.
Long GIFs loop a truncated preview, not their entire original duration.

## Packaging and development

`assets/` includes the desktop entry and SVG icon. Install the binary into
/usr/bin, the desktop entry into /usr/share/applications, and the icon into
/usr/share/icons/hicolor/scalable/apps.

```sh
cargo test --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
python3 tests/hash_compatibility.py
python3 -I tests/test_cef_startup_repro.py
python3 -I tests/test_renderer_compat_fixtures.py
```

### Vendored patches

The vendored xattr 0.2.3 is a transitive GPUI dependency patched solely to use
Linux ENODATA instead of libc's removed ENOATTR alias. Its upstream MIT/Apache
licenses are retained. Cargo.lock pins the dependency graph.

The vendored blade-graphics 0.7.1 (MIT, kvark/blade; GPUI 0.2.2's Linux
renderer) is patched in `src/vulkan/surface.rs` and `src/vulkan/mod.rs`. When
`vkAcquireNextImageKHR` returns `VK_ERROR_OUT_OF_DATE_KHR`, upstream returned an
unpresentable frame and never rebuilt the swapchain, so every later frame was
silently dropped until the window changed size. NVIDIA's Wayland driver does this
right after the first frame on niri (niri-wm/niri#2335, zed-industries/zed#50734):
the window kept showing `Verifying…` while layout and hit-testing had moved on.
The patched surface rebuilds its swapchain with its last configuration and
acquires again. The crate-level lint allow only silences upstream warnings that
Cargo no longer caps for a path dependency.

The vendored gpui 0.2.2 (Apache-2.0, `vendor/gpui/LICENSE-APACHE`; `examples/`
omitted to keep the repository small) carries six small fixes needed for Wayland
touch and safe Vulkan texture teardown, all of which are upstream candidates:

- Wayland `wl_touch` contact tracking, single-tap click synthesis, and gesture
  cancellation (`src/interactive.rs`, `src/window.rs`,
  `src/platform/linux/wayland/client.rs`).
- Wayland `zwp_text_input_v3` IME activation gated on active text input
  handlers, including touch-only seats without a hardware keyboard
  (`src/platform/linux/wayland/client.rs`,
  `src/platform/linux/wayland/window.rs`).
- Wayland `wl_output` rotation transform handling, `Mode::Current` filtering,
  and incremental output updates (`src/platform/linux/wayland/client.rs`).
- `xdg_toplevel::State::Activated` focus synchronization for touch-only seats
  (`src/platform/linux/wayland/window.rs`).
- Deferred Blade atlas texture and view destruction until after the GPU frame
  fence completes (`src/platform/blade/blade_atlas.rs`,
  `src/platform/blade/blade_renderer.rs`).
- Float literal disambiguation in `src/taffy.rs` for newer Rust toolchains.

Gallery-specific gesture mapping and touch widgets stay in
`src/bin/wpe-gallery-mobile/`.

Feature comparison references:
[Windows browser and playlist changes](https://store.steampowered.com/news/posts/?appgroupname=Wallpaper+Engine&appids=431960&enddate=1623502818&feed=steam_community_announcements),
[application rules and display profiles](https://help.wallpaperengine.io/en/functionality/wallpaperperapp.html),
[Wallpaper Engine editor](https://docs.wallpaperengine.io/en/scene/overview.html).
Renderer compatibility belongs in linux-wallpaperengine; gallery issues tagged
`upstream` distinguish that work.

MIT licensed; see [LICENSE](LICENSE).

## Safety reviews and content verification

The whitelist lives at `$XDG_CONFIG_HOME/wpe-gallery/whitelist.json`
(default `~/.config/wpe-gallery/whitelist.json`). It is private user-maintained
configuration. WPE Gallery ships no approved IDs and never approves an item itself.
The format is one JSON object keyed by Workshop ID:

```json
{
  "1234567890": {
    "verdict": "safe",
    "reviewed": "2026-11-16",
    "reviewer": "Your reviewer name",
    "notes": "What was inspected and any limitations",
    "content_hash": "0000000000000000000000000000000000000000000000000000000000000000"
  },
  "2345678901": {
    "verdict": "blocked",
    "reviewed": "2026-11-16",
    "reviewer": "Your reviewer name",
    "notes": "Reason this item must not run",
    "content_hash": "0000000000000000000000000000000000000000000000000000000000000000"
  }
}
```

Zero hashes above are placeholders, not reviews. Use `blocked` and explain the
reason in `notes` for blocklist entries. A safe entry must have a lowercase
64-character SHA-256 content hash. Required fields are verdict, reviewed
(YYYY-MM-DD), reviewer (nonempty), notes and content_hash. Missing/malformed
whitelists authorize nothing. Entries may optionally include `type` (for example
`scene`, `video` or `web`) and other producer metadata. Unknown per-entry fields
are ignored; they do not authorize an item or replace any required field or its
validation.

Safe-only filtering starts on. Tiles and details show Safe, Unreviewed or Blocked.
A safe verdict becomes Safe only after its complete local tree matches its review.
Changed content is Unreviewed and requires a new review. Toggle Safe only off to
inspect other items; this does not permit applying them. Reload reviews after
editing the file or after Steam updates. Verification runs off the UI thread;
Apply always rereads the whitelist and rehashes, independently of cached badges.

To keep startup fast, the gallery's badge pass caches hashes in
`$XDG_CACHE_HOME/wpe-gallery/hashes.v1` (default `~/.cache/wpe-gallery/hashes.v1`,
mode 0600). Each record holds the Workshop ID, canonical item path, a digest of
the tree's lstat fingerprint (relative path, type, size, mtime, device, inode and
ctime of every entry including the root) and the resulting content hash. An item
is reread only when its fingerprint changes. Userland can restore mtime but not
ctime, so an ordinary edit is rehashed even if its size and mtime are restored.
The cache is used only on filesystems where the kernel owns ctime (ext4, btrfs,
xfs, f2fs, tmpfs, bcachefs) and only for trees whose newest ctime predates
hashing by two seconds. ctime is still not proof of unchanged bytes (writes
through a shared mmap can skip it), so the cache only affects badges: Apply, the
launcher and Recheck always hash the whole tree. Deleting the file is always
safe; a corrupt or unwritable cache only costs a rehash.

To compute a hash without approving or executing anything:

```sh
wpe-gallery --content-hash /path/to/steamapps/workshop/content/431960/1234567890
wpe-gallery --renderer-args  # verify and print the proposed CLI; no renderer/unit starts
```

The final hash contract is `wpe-gallery-content-v1`: ASCII domain name plus NUL;
all files and directories below the item root, sorted by UTF-8 relative POSIX
path bytes; ASCII D/F tag, big-endian u64 path byte length, path bytes; files add
big-endian u64 file byte length and raw bytes. Hidden files, previews, project.json,
original scene.pkg bytes and empty directories all count. Root path, timestamps,
permissions and unpacked package entries do not. Symlinks, special files,
non-UTF-8 names and detected file/directory changes fail verification. Duplicate
installed copies of one ID are refused instead of choosing a potentially
different copy. The [triage scanner](tools/triage/README.md) uses the same format.

The dedicated non-GUI launcher shares this verifier. It validates requested
assignments, then tries the corresponding last-safe assignment for each rejected
output and logs the rejection/fallback to stderr (the service journal). Last-safe
assignments are stored in `linux-wallpaperengine/last-safe-assignments.json`
after a verified launch plan and are fully rechecked against the current whitelist
and disk on every use. If neither request nor fallback verifies, that output is
omitted. If none verifies, no renderer starts. Legacy WPE_BG also requires a review.
A missing helper when upgrading from 0.1 fails closed.

A review and matching hash are an authorization record, not a malware detector
or sandbox. Hashes cover the reviewed local files, not downloaded network content,
renderer assets, dependencies or files changed after verification. Close Steam
or pause updates while reviewing/applying when a stable snapshot is needed.
Renderer/media-parser vulnerabilities and active tampering after verification
are outside this mechanism.

## Static wallpaper triage

The stdlib-only [triage tool](tools/triage/README.md) inventories Workshop files
and packed SceneScript without running wallpapers. Its documentation specifies
the `wpe-gallery-content-v1` SHA-256 contract for whitelist integration. Private scan
results and review decisions are kept outside this repository.


X11 display regression (requires an agent-owned headless sway with Xwayland,
Pillow, ffmpeg and the installed renderer; installs nothing):

```sh
cargo build --bins --example display_apply
python3 tests/x11_displays.py target
```

Run it inside the test compositor's private environment with
`XDG_SESSION_TYPE=x11`, its Xwayland `DISPLAY`, no `WAYLAND_DISPLAY`,
`SWAY_WAYLAND_DISPLAY` naming the compositor socket, a private session D-Bus and
a private `HOME` (with `XDG_CONFIG_HOME` inside it) that links only
`.local/share/Steam/steamapps/common/wallpaper_engine`. Fixtures and logs stay in
that `HOME`. It refuses
non-HEADLESS outputs, uses synthetic video wallpapers, software GL and a mock
systemctl, and covers a synthetic EDID identity, clone, span, hotplug restarts,
reconnects during Apply, profiles and a failed replacement on a rootful Xwayland. The caller owns
compositor teardown.

Pointer regression (requires an agent-owned headless sway, Pillow, clang and Wayland
development tools; installs nothing):

```sh
python3 tests/gui_pointer.py /private/path/headless-env.json
```

The environment JSON must specify the test compositor's WAYLAND_DISPLAY and
SWAYSOCK. The test refuses non-HEADLESS outputs, uses synthetic wallpapers and a
mock systemctl, and stops its app and virtual pointer afterwards. The caller owns
compositor teardown. Do not point it at a live desktop.


Initial tiled-window repaint regression (requires Pillow in addition to the GUI
test tools):

```sh
python3 tests/gui_startup.py /private/path/nested-niri-env.json
```

Start headless sway in a private XDG_RUNTIME_DIR (mode 0700), unset inherited
WAYLAND_DISPLAY, DISPLAY and NIRI_SOCKET, then start nested niri inside that sway.
Use a fractional-scale output and a normal initial column, for example
`output "winit" { scale 1.25; }` and
`layout { default-column-width { fixed 1331; }; }`.
Pass the nested compositor's environment JSON. The test builds
`tests/vulkan/out_of_date_layer.c` (needs `cc`) and loads it as an explicit
Vulkan layer for the app only; it makes the first configured swapchain report
out-of-date after two frames, reproducing the NVIDIA/niri failure on any GPU.
If zenity is installed it takes focus so the gallery is idle and unfocused
when verification completes. The test verifies the app's
runtime and sockets before screenshots, waits for an asynchronous hash check to
finish without resizing, asserts painted thumbnails and logged swapchain
recovery, then exercises column resize and fullscreen/return. It also captures a malformed-whitelist diagnostic.
Stop both test compositors afterwards. No test should use the live runtime.

During verification the gallery shows `Verifying N wallpapers…` with progress.
A whitelist read/parse failure shows the full path and diagnostic in the gallery;
it does not display the completed-but-empty safe-library message. Reload reviews
after correcting the file.

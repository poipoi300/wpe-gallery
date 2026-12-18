---
name: WPE Gallery
description: A native wallpaper library with matte black glass surfaces and a persistent inspector.
colors:
  canvas: "#161717"
  pane: "#242626"
  artwork-ground: "#111212"
  foreground: "#f2f1ed"
  secondary-text: "#aaaead"
  control: "#292b2a"
  control-hover: "#333633"
  divider: "#373937"
  apply: "#d8e8da"
  apply-text: "#19251d"
  selection: "#b1ccb6"
typography:
  body:
    fontFamily: Inter
    fontSize: "14px"
    fontWeight: 400
  app-title:
    fontFamily: Inter
    fontSize: "18px"
    fontWeight: 600
  wallpaper-title:
    fontFamily: Inter
    fontSize: "25px"
    fontWeight: 600
rounded:
  control: "7px"
  tile: "9px"
spacing:
  tile-gap: "14px"
  pane: "20px"
  gallery: "24px"
components:
  button-primary:
    backgroundColor: "{colors.apply}"
    textColor: "{colors.apply-text}"
    rounded: "{rounded.control}"
  button-secondary:
    backgroundColor: "{colors.control}"
    textColor: "{colors.foreground}"
    rounded: "{rounded.control}"
  wallpaper-tile:
    textColor: "{colors.foreground}"
    rounded: "{rounded.tile}"
  tag:
    textColor: "{colors.secondary-text}"
---

# WPE Gallery

## Surfaces and light

A single static grain image gives the black canvas a matte finish. A translucent inspector lets that texture show through. A thumbnail’s caption reflects the bottom edge of its visible crop. The inspector extends a small blurred copy of the current preview frame past its edges, with the light fading into black. The decoder prepares these textures once per frame. Pearl green identifies the selected tile and the Apply action across all artwork colors.

## Layout

The library opens directly on the grid beneath a compact wrapping browsing header: search input, collection scope menu, Filters popover, Sort menu with direction toggle, Refresh button, a matte warning diagnostics button when folders are skipped, collections fail to load, or renderer compatibility warnings apply, and a muted result count. The grid has one to twelve columns of 16:9 crops. A title sits below each image and scrolls on hover when it exceeds the caption width. The pearl outline follows the item being inspected, a pearl star pill marks favourites, and an “On” badge identifies the saved assignment for the chosen display.

The right-hand inspector contains the display menu and settings gear. Drag its divider to resize it from the default width of 344 logical pixels. A window resize keeps the inspector at its saved width while it fits. The gear holds thumbnail size, artwork edge lighting, the Safe only filter, Reload reviews, preview animation and Wallpaper playback. Thumbnail size, lighting, preview animation, preferred sidebar width and sort order persist between launches. Favourites and named collections persist separately in `collections.json`.

**Browse Steam Workshop** (Alt+W) stays available in the wrapping header with
an empty library. **Open Workshop page** (Alt+Shift+W) appears under a valid
Workshop ID in the inspector, with **Open in Steam** beside it for the same
page in the Steam app. All three use secondary buttons with an external-link
icon and open the browser or Steam on activation. Enter activates a focused
Workshop button, and Escape returns focus to the gallery. When the item’s
library has Steam’s download record, a Steam row above the Workshop ID reads
Downloaded or Update waiting; Update waiting adds a muted line pointing to
Refresh. The row never claims an item is up to date.

In a dialog with a scrolling area (Wallpaper playback, Playlists and schedules, Local projects and its project and file lists), and in the inspector body, moving keyboard focus to a control scrolls the area by the least amount that shows the control's whole row or field, label included. A click on a label or other unfocusable part of the inspector returns focus to the gallery, so the body doesn't scroll. F6 always shows the property row it focuses, even one that already had focus. Mouse scrolling never moves focus, and the area doesn't jump back until focus moves again. Selecting another wallpaper opens the inspector at the top; reselecting or reloading the same one keeps its scroll position.

Enter applies and Tab cycles displays only while the gallery itself has focus. Shift+Tab from the gallery moves to the controls; there, Tab and Shift+Tab move between the controls of the header and the inspector, and Enter or Space activates the focused control alone. The favourite button, the collection checkboxes and the sort direction and Refresh buttons keep keyboard focus after Enter or Space, while a mouse click on them returns focus to the gallery. Escape on any header or inspector control returns focus to the gallery. New collection…, pressed from the keyboard, gets focus back when its dialog closes; clicked, it hands focus to the gallery. The arrow keys move the selection from a focused control too. When the focused control disappears, like Review details after the arrows select an unreviewed wallpaper, or Apply while a change applies, the gallery takes focus, unless a dialog or sheet is open. The menus and popovers of the header and the inspector (scope, sort, Filters, diagnostics, display and gallery settings) open by mouse, or with Enter or Space on their focused trigger; Down opens a menu too. A menu opened from the keyboard has its first item selected, and a popover opened from the keyboard takes focus. A menu item chosen with Enter, or a menu or popover closed with Escape, returns focus to what held it when the menu or popover opened: its trigger, when opened from the keyboard or clicked after the user tabbed there, otherwise the gallery or the control they were on. A choice or close by mouse returns focus to the gallery, unless the same click focused something else, such as another popover or the search field, which keeps focus. A dialog opened from one of them closes back the same way: to that element when it was chosen by keyboard, to the gallery when it was clicked. The dialogs that Ctrl+Shift+J, Ctrl+Shift+L and Ctrl+Shift+P open close back to the gallery. A key held while it moves focus stops repeating where focus went: a held Escape that closes a popover stays on its trigger, and a held Enter that chooses a menu item doesn't go on to apply in the gallery. A held Tab or Shift+Tab still moves on through the controls, and a held arrow keeps moving the selection while focus stays put. A window resize leaves keyboard focus where it was, on a control or inside an open popover.

Wallpaper playback uses a dialog with labeled fields, plain-language control states and a separate Save action. Its text states when settings take effect and identifies options unavailable with the installed renderer. A control that another setting makes irrelevant stays in place, disabled, with a hint naming that setting. The playable-content gate remains at Apply.

A Live audio row stays in view below the scrolling playback options. Its button opens a second dialog over the first that reports the running wallpaper's sound in plain sentences, with a Check again action. Escape closes only that dialog and returns focus to its button. When there is no report, for example because nothing is running, a warning-coloured message says why.

Playlists and schedules opens from the gear. Its dialog has Playlists, Schedules
and Application rules tabs, a persistent shortcut profile picker, and separate
Save and Start controls. Ordered entries have named move and remove buttons.
The inspector footer exposes Stop while automation runs. The dialog gives
explicit display targeting, local-time and niri requirements, and shortcut scope.

On Linux, **Local projects…** opens from the gear or Ctrl+Shift+J. One dialog
provides an explicitly labeled source path, local draft selection, and saved
title and description fields. Create web project starts from a template.
Copy folder path and Open folder sit together above the draft details. Open
folder and Open file hand the draft to the configured external tool. Refresh
from disk reloads edits made there. Save metadata, Validate files and Export
copy are distinct actions. Validation and copy progress stay in the dialog,
apart from the installed gallery's safety status.

The draft's Files section lists each file as a selectable row with its path,
type and size. Main, Preview and Not referenced tags follow on the same row.
A separate labeled path field feeds Add file and Replace selected. Actions that
cannot apply are disabled: Remove for the main file and Set as preview for
non-images. Remove asks for confirmation in place. The button names the file,
a Keep file button appears beside it, and the status line warns that the
deletion is permanent. Escape cancels a pending removal. Not referenced is a
tag in the file's row and a normal-colored status note, not an error.
Missing references and launch failures use the warning color. A failed
launch can add the end of the tool's error output as a muted second line.
The editor command lives in a collapsed section at the bottom of the dialog.
It shows the saved command and opens to a field with Save command and Use
default. Enter in the path field adds the file, and Enter in the command field
saves it. After a file action (add, replace, set preview, remove or Keep
file), focus returns to the path field, because the button just used is often
disabled afterwards.

The inspector fits the entire selected preview in an aspect-aware frame. A favourite toggle sits beside the title. It lists tags, type, content rating, resolution, file size, updated and added dates, Workshop ID, property count, collection memberships (with a “New collection…” dialog), description, verification status and compatibility notes (including unsupported wallpaper types and detected renderer CEF link-order warnings for web wallpapers). Review details expand to show the reviewer, date, notes and hash. The body scrolls independently above the pinned Apply button. Scene properties
sit below metadata and collections. Each control has a visible default, and
edited rows offer Reset. Save properties preserves choices for the wallpaper.
The editor uses a hex field with a swatch for colors, step buttons next to
sliders and plain path inputs for local files. F6 enters the controls;
Escape, or Enter in a text field, returns focus to the gallery.

Projects that declare audio processing show that declaration with a renderer
compatibility hint. On Linux, the same group opens the existing Wallpaper
playback dialog to check Audio processing. Scenes whose scripts handle cursor
events or read the button state show a Pointer reactive row in the same style.
When the renderer probe confirms a gap for a scene, a muted line under the
matching row explains it in place of the general hint; the notes never add a
warning colour or a diagnostics entry.

## Components and states

Use GPUI Kit controls (`Input`, `Button`, `DropdownMenu`, `Popover`, `Dialog`, `Checkbox`, `Switch`, `Collapsible`, `Tag`), labels, icons and layout primitives throughout. The artwork and grain use GPUI image elements. Keep thumbnail frames static. Animate only the hovered overflowing title and the visible selected GIF in the active gallery. Offer a persistent setting for preview animation.

Safe only defaults on. When it is off, an overlaid status tag identifies unverified or blocked items. The inspector gives the reason and disables Apply. Loading, refreshing, verification errors, empty libraries, search/filter mismatches, empty favourites and empty collections have distinct messages.

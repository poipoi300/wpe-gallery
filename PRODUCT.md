# WPE Gallery
## Platform
Native cross-platform Rust desktop application using GPUI. Linux/Wayland is the
first supported Apply backend; other operating systems can browse local libraries.
## Users and task
Wallpaper Engine owners choose an installed Steam Workshop wallpaper, inspect its
preview and metadata, select an output, and apply it via linux-wallpaperengine.
## Contract
Use GPUI Kit components for the display menu, wallpaper library and persistent
right-hand inspector. The matte black glass surfaces pick up light from each preview.
Discover Steam libraries rather than assuming a library location. Preserve renderer
FPS and pause defaults. Expose verified renderer startup options and report their
availability. Preview work must be bounded and idle work minimal.
## Stack
Rust, GPUI, systemd user service, linux-wallpaperengine. MIT licensed.
## Scope
Local installed wallpapers only in v1. Playback settings apply to the shared
renderer at startup. Playlists, daily schedules and application rules are
opt-in and run while the gallery is open. Subscription, editing and additional
playback policies are tracked as future issues. No Steam account integration.

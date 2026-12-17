//! Drives the gallery's display menu actions from a shell, for isolated
//! end-to-end tests of the renderer service (see `tests/x11_displays.py`).
//!
//! ```text
//! display_apply outputs
//! display_apply apply OUTPUT WALLPAPER_ID [independent|clone|span] [GO_FILE]
//! display_apply save-profile NAME
//! display_apply restore-profile NAME
//! display_apply restore-independent
//! ```
//!
//! Like the gallery, Apply targets the displays listed when it starts. With
//! GO_FILE it lists them, prints `listed`, and waits for GO_FILE to exist
//! before applying, so a test can change the displays in between.
use anyhow::{Context, Result, bail};
use wpe_gallery::{
    backend::{self, Platform},
    library::{self, GroupMode},
    properties::Overrides,
};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let snapshot = || backend::discover().context("Cannot list the connected displays.");
    let applied = match args.as_slice() {
        ["outputs"] => {
            println!("{}", serde_json::to_string_pretty(&snapshot()?)?);
            return Ok(());
        }
        ["apply", output, wallpaper, rest @ ..] => {
            let listed = snapshot()?;
            let target = listed
                .iter()
                .find(|o| o.name == *output)
                .with_context(|| format!("{output} is not connected."))?
                .clone();
            let group = match rest.first().copied().unwrap_or("independent") {
                "independent" => None,
                "clone" => Some((GroupMode::Clone, listed.clone())),
                "span" => Some((GroupMode::Span, listed.clone())),
                mode => bail!("unknown mode {mode}"),
            };
            if let Some(go) = rest.get(1) {
                println!("listed");
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
                while !std::path::Path::new(go).exists() {
                    anyhow::ensure!(std::time::Instant::now() < deadline, "{go} never appeared");
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            Platform.apply(&target, group, wallpaper, &Overrides::default())?
        }
        ["save-profile", name] => {
            library::save_profile(&library::config_path(), name)?;
            return Ok(());
        }
        ["restore-profile", name] => Platform.restore_profile(name, &snapshot()?)?,
        ["restore-independent"] => Platform.restore_independent(&snapshot()?)?,
        _ => bail!(
            "usage: display_apply outputs | apply OUTPUT WALLPAPER_ID [independent|clone|span] [GO_FILE] | save-profile NAME | restore-profile NAME | restore-independent"
        ),
    };
    let names: Vec<_> = applied.iter().map(|o| o.name.as_str()).collect();
    println!("applied {}", names.join(","));
    Ok(())
}

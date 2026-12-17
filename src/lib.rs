pub const APP_ID: &str = "io.github.poipoi300.wpe-gallery";

pub mod automation;
pub mod backend;
pub mod browse;
pub mod collections;
#[cfg(target_os = "linux")]
pub mod editor;
pub mod hash_cache;
pub mod library;
pub mod media;
#[cfg(target_os = "linux")]
pub mod projects;
pub mod properties;
pub mod renderer;
pub mod safety;
pub mod workshop_state;

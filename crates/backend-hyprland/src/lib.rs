#![cfg(target_os = "linux")]
mod apps;
mod hypr;
mod restore;
pub use hypr::Hyprland;
pub use restore::{Failed, Outcome};
#[cfg(test)]
mod browser_tests;
mod browsers;
mod plan;
pub use plan::ThawPlan;

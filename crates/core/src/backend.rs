//! Platform contract. Enumeration must not mutate desktop state. Implementations must identify
//! the exact newly launched window or return None; they must not claim a pre-existing client.
use crate::{
    model::{Monitor, Window, Workspace},
    planner::Direction,
};
use anyhow::Result;

pub enum Placement<'a> {
    Float(bool),
    Workspace(i32),
    Geometry {
        at: [i32; 2],
        size: [i32; 2],
    },
    Resize([i32; 2]),
    Dock {
        beside: &'a str,
        direction: Direction,
    },
}
pub trait Backend {
    fn windows(&self) -> Result<Vec<Window>>;
    fn monitors(&self) -> Result<Vec<Monitor>>;
    fn workspaces(&self) -> Result<Vec<Workspace>>;
    fn capture(&self, state: &std::path::Path, scope: &[i32]) -> Result<Vec<Window>>;
    fn launch(&self, window: &Window) -> Result<Option<Window>>;
    fn place(&self, address: &str, placement: Placement<'_>) -> Result<()>;
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub mod planned {
    use super::*;
    #[cfg(target_os = "windows")]
    pub struct Windows;
    #[cfg(target_os = "macos")]
    pub struct MacOs;
    #[cfg(target_os = "windows")]
    type Native = Windows;
    #[cfg(target_os = "macos")]
    type Native = MacOs;
    impl Backend for Native {
        fn windows(&self) -> Result<Vec<Window>> {
            anyhow::bail!("native backend not implemented")
        }
        fn monitors(&self) -> Result<Vec<Monitor>> {
            anyhow::bail!("native backend not implemented")
        }
        fn workspaces(&self) -> Result<Vec<Workspace>> {
            anyhow::bail!("native backend not implemented")
        }
        fn capture(&self, _: &std::path::Path, _: &[i32]) -> Result<Vec<Window>> {
            anyhow::bail!("native backend not implemented")
        }
        fn launch(&self, _: &Window) -> Result<Option<Window>> {
            anyhow::bail!("native backend not implemented")
        }
        fn place(&self, _: &str, _: Placement<'_>) -> Result<()> {
            anyhow::bail!("native backend not implemented")
        }
    }
}

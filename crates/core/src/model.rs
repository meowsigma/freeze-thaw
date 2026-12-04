use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Window {
    pub class: String,
    pub title: String,
    pub floating: bool,
    pub at: [i32; 2],
    pub size: [i32; 2],
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub address: String,
    pub workspace: i32,
    #[serde(default = "unknown_monitor")]
    pub monitor: i32,
    #[serde(default)]
    pub monitor_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub saved: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub windows: Vec<Window>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
#[derive(Debug, Deserialize)]
pub struct Monitor {
    pub id: i32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub focused: bool,
    #[serde(rename = "activeWorkspace")]
    pub active: Workspace,
}
#[derive(Debug, Deserialize)]
pub struct Workspace {
    pub id: i32,
    #[serde(default)]
    pub windows: usize,
    #[serde(default)]
    pub monitor: String,
}
pub fn tracked(e: &Window) -> bool {
    e.workspace > 0 && launchable(e)
}
pub fn launchable(e: &Window) -> bool {
    e.class != "mullvad-vpn"
}
pub fn sort_windows(wins: &mut [Window]) {
    wins.sort_by_key(|e| (e.workspace, e.at));
}
fn unknown_monitor() -> i32 {
    -1
}

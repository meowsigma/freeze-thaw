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
    /// Local document backing this window, when a platform can identify one.
    ///
    /// Snapshots are private state. Deliberately keep this out of thaw previews
    /// so document paths are not exposed by diagnostic output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_path: Option<String>,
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
fn optional_workspace_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i32, D::Error> {
    Ok(Option::<i32>::deserialize(d)?.unwrap_or(0))
}
#[derive(Debug, Deserialize)]
pub struct Workspace {
    #[serde(default, deserialize_with = "optional_workspace_id")]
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

#[cfg(test)]
mod tests {
    use super::Window;

    #[test]
    fn document_path_round_trips_without_changing_old_snapshots() {
        let old: Window = serde_json::from_str(
            r#"{"class":"TextEdit","title":"Untitled","floating":true,"at":[1,2],"size":[3,4],"workspace":1}"#,
        )
        .unwrap();
        assert_eq!(old.document_path, None);

        let window = Window {
            document_path: Some("/Users/example/Notes/plan Ω.txt".into()),
            ..old
        };
        let json = serde_json::to_value(&window).unwrap();
        assert_eq!(json["document_path"], "/Users/example/Notes/plan Ω.txt");
        let restored: Window = serde_json::from_value(json).unwrap();
        assert_eq!(restored.document_path, window.document_path);
    }

    #[test]
    fn special_workspace_without_numeric_id_decodes_as_untracked() {
        // Hyprland 0.57+ omits `id` on special workspaces such as special:scratchpad.
        let special: super::Workspace = serde_json::from_str(
            r#"{"address":"special:scratchpad","type":"special","name":"special:scratchpad","monitor":"DP-2","windows":1}"#,
        )
        .unwrap();
        assert_eq!(special.id, 0);
        assert_eq!(special.windows, 1);

        let null_id: super::Workspace =
            serde_json::from_str(r#"{"id":null,"name":"special:magic"}"#).unwrap();
        assert_eq!(null_id.id, 0);

        let w = Window {
            class: "foot".into(),
            workspace: special.id,
            ..Default::default()
        };
        assert!(!super::tracked(&w));
    }
}

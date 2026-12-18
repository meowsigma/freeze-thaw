use crate::{
    matching::{norm_title, pair},
    model::{Monitor, Snapshot, Window, launchable, sort_windows},
    store::{Store, load},
};
use anyhow::Result;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

pub fn label(e: &Window) -> String {
    let t = norm_title(&e.title);
    let fallback = e
        .shell_cmd
        .as_deref()
        .and_then(|s| s.split_whitespace().next())
        .filter(|_| e.class == "foot")
        .unwrap_or(&e.class);
    (if t.is_empty() { fallback } else { t })
        .chars()
        .take(38)
        .collect()
}
fn info(file: &Path, s: &Snapshot) -> Value {
    json!({"file":file,"when":s.saved,"name":s.name.as_deref().unwrap_or(""),"count":s.windows.len()})
}
pub fn monitor_labels(monitors: &[Monitor]) -> Vec<(&Monitor, &str)> {
    let mut sorted: Vec<_> = monitors.iter().collect();
    sorted.sort_by_key(|m| (m.x, m.y));
    let names: Vec<_> = match sorted.len() {
        1 => vec![""],
        2 => vec!["left", "right"],
        3 => vec!["left", "middle", "right"],
        _ => sorted.iter().map(|m| m.name.as_str()).collect(),
    };
    sorted.into_iter().zip(names).collect()
}
pub fn build_status(
    src: Option<(&str, &str, &Snapshot)>,
    live: &[Window],
    monitors: &[Monitor],
    pending: bool,
) -> Value {
    let labeled = monitor_labels(monitors);
    let monitors: Vec<_> = labeled.iter().map(|(m, _)| *m).collect();
    let mut out = json!({"source":null,"open":live.len(),"missing":0,"missing_list":[],"workspaces":[],"monitors":labeled.iter().map(|(m,l)|json!({"name":m.name,"label":l})).collect::<Vec<_>>(),"freezes":[],"autosaves":[],"undo":null,"pending":false,"last_thaw":null});
    if let Some((path, kind, d)) = src {
        out["source"] = info(Path::new(path), d);
        out["source"]["kind"] = json!(kind);
        let mut saved = d.windows.clone();
        sort_windows(&mut saved);
        let mut ws = BTreeMap::<_, (&str, usize, usize)>::new();
        let mut missing = vec![];
        for (e, matched) in saved.iter().zip(pair(&saved, live)) {
            let w = ws.entry(e.workspace).or_insert((&e.monitor_name, 0, 0));
            w.1 += 1;
            if matched.is_none() && launchable(e) {
                w.2 += 1;
                missing.push(json!({"name":label(e),"ws":e.workspace}));
            }
        }
        let mut ws: Vec<_> = ws.into_iter().collect();
        ws.sort_by_key(|(i, (name, _, _))| {
            (
                monitors.iter().position(|m| m.name == *name).unwrap_or(99),
                *i,
            )
        });
        out["workspaces"]=json!(ws.into_iter().map(|(id,(monitor,count,missing))|json!({"ws":id,"monitor":monitor,"count":count,"missing":missing})).collect::<Vec<_>>());
        out["missing"] = json!(missing.len());
        out["pending"] = json!(pending && !missing.is_empty());
        out["missing_list"] = json!(missing);
    }
    out
}
pub fn write_status(
    store: &Store,
    live: &[Window],
    monitors: &[Monitor],
    now: f64,
) -> Result<Value> {
    let mut warnings = vec![];
    let resolved = store.resolve_source(None, &mut warnings)?;
    write_status_for_with_warnings(
        store,
        live,
        monitors,
        now,
        resolved.as_ref().map(|(p, s)| (p.as_path(), s)),
        &warnings,
    )
}
pub fn write_status_for(
    store: &Store,
    live: &[Window],
    monitors: &[Monitor],
    now: f64,
    src: Option<&Path>,
    data: Option<&Snapshot>,
) -> Result<Value> {
    write_status_for_with_warnings(store, live, monitors, now, src.zip(data), &[])
}
pub fn write_status_for_with_warnings(
    store: &Store,
    live: &[Window],
    monitors: &[Monitor],
    now: f64,
    source: Option<(&Path, &Snapshot)>,
    warnings: &[String],
) -> Result<Value> {
    let (src, data) = source.unzip();
    let path = src.and_then(Path::to_str);
    let mut out = build_status(
        path.zip(data).map(|(p, d)| {
            (
                p,
                if src.and_then(Path::parent) == Some(store.path("freezes").as_path()) {
                    "freeze"
                } else {
                    "auto"
                },
                d,
            )
        }),
        live,
        monitors,
        store.path("pending-thaw").exists(),
    );
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    for folder in ["freezes", "autosaves"] {
        out[folder] = json!(
            store
                .list(folder)
                .into_iter()
                .rev()
                .filter_map(|p| {
                    let mut i = info(&p, &load(&p)?);
                    i["current"] = json!(src == Some(&p));
                    Some(i)
                })
                .collect::<Vec<_>>()
        );
    }
    if let Some(u) = store.get::<Value>("undo.json") {
        out["undo"] = match u["action"].as_str() {
            Some("freeze") => json!(format!(
                "remove the {} freeze",
                u["when"].as_str().unwrap_or("")
            )),
            Some("use") => json!("switch back"),
            _ => Value::Null,
        };
    }
    if let Some(t) = store.get::<Value>("last-thaw.json")
        && now - t["at"].as_f64().unwrap_or(0.0) < 900.0
    {
        out["last_thaw"] = t["items"].clone();
    }
    // Quickshell FileView watches the inode, not the parent directory.
    fs::write(store.path("status.json"), serde_json::to_vec(&out)?)?;
    Ok(out)
}

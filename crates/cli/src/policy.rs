use super::*;
use freeze_thaw_core::model::Window;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
};
pub fn lock(s: &Store) -> Result<File> {
    let dir = File::open(&s.root)?;
    use std::os::fd::AsRawFd;
    // SAFETY: the directory descriptor remains open until the guard is dropped.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        anyhow::bail!(
            "Layout lock unavailable: {}",
            std::io::Error::last_os_error()
        )
    }
    Ok(dir)
}
pub fn scope(s: &Store, ws: &[i32]) -> Result<Vec<i32>> {
    if !ws.is_empty() {
        return Ok(ws.to_vec());
    }
    let path = s.path("scope.json");
    if !path.try_exists()? {
        return Ok(vec![]);
    }
    let v: Vec<i32> = serde_json::from_slice(&fs::read(path)?)?;
    anyhow::ensure!(
        v.iter().all(|i| *i > 0),
        "invalid saved workspace selection"
    );
    Ok(v)
}
pub fn configure(s: &Store, value: &str) -> Result<()> {
    let mut ids = if value == "all" {
        vec![]
    } else {
        value
            .split(',')
            .map(ws_id)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(anyhow::Error::msg)?
    };
    ids.sort();
    ids.dedup();
    s.initialize()?;
    let _guard = lock(s)?;
    s.put("scope.json", &ids)?;
    println!("Workspace scope: {value}");
    Ok(())
}
pub fn prepare(s: &Store, d: &mut Snapshot, ws: &[i32], instance: &str) -> Result<()> {
    let ids = scope(s, ws)?;
    let l = ledger(s, instance)?;
    d.windows
        .retain(|w| ids.is_empty() || ids.contains(&w.workspace));
    freeze_thaw_core::model::sort_windows(&mut d.windows);
    for w in &mut d.windows {
        w.extra.remove("restore_binding");
        w.extra.remove("restore_pending");
        let key = key(&d.saved, w);
        if let Some(binding) = l["slots"].get(&key) {
            w.extra.insert("restore_binding".into(), binding.clone());
        }
        if l["waiting"][&key]
            .as_f64()
            .is_some_and(|until| (0.0..=180.).contains(&(until - now())))
        {
            w.extra.insert("restore_pending".into(), json!(true));
        }
    }
    Ok(())
}
fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn key(stamp: &str, w: &Window) -> String {
    let mut hash = DefaultHasher::new();
    (
        stamp,
        &w.class,
        w.workspace,
        w.at,
        w.size,
        &w.address,
        w.pid,
        &w.shell_cmd,
        w.extra.get("tabs"),
    )
        .hash(&mut hash);
    format!("{:016x}", hash.finish())
}
fn ledger(s: &Store, instance: &str) -> Result<Value> {
    let path = s.path("bindings.json");
    if path.try_exists()? {
        let value: Value = serde_json::from_slice(&fs::read(path)?)
            .context("invalid bindings.json; inspect recovery state before retrying")?;
        anyhow::ensure!(
            value["instance"].is_string()
                && ["slots", "waiting", "quarantine"]
                    .iter()
                    .all(|k| value[k].is_object()),
            "malformed bindings.json; refusing to drop recovery evidence"
        );
        if value["instance"] == instance {
            return Ok(value);
        }
    }
    Ok(json!({"instance":instance,"slots":{},"waiting":{},"quarantine":{}}))
}
pub fn filter(s: &Store, instance: &str, wins: &mut Vec<Window>) -> Result<()> {
    let l = ledger(s, instance)?;
    filter_parked(&l, wins);
    Ok(())
}
fn filter_parked(l: &Value, wins: &mut Vec<Window>) {
    // Legacy entries lack a parking location. Only recover those sharing a workspace with an ordinary terminal.
    let occupied: std::collections::HashSet<_> = wins
        .iter()
        .filter(|w| w.class == "foot" && l["quarantine"].get(&w.address).is_none())
        .map(|w| w.workspace)
        .collect();
    wins.retain(|w| {
        let q = &l["quarantine"][&w.address];
        let adopted = w.workspace > 0
            && q.get("parked_workspace")
                .and_then(Value::as_i64)
                .map_or_else(
                    || occupied.contains(&w.workspace),
                    |old| old != i64::from(w.workspace),
                );
        adopted
            || !(q["pid"] == w.pid
                && q["class"] == w.class
                && w.extra
                    .get("proc_identity")
                    .is_some_and(|k| k.is_string() && q["process"] == *k))
    });
}
pub fn begin(
    s: &Store,
    instance: &str,
    d: &Snapshot,
    slots: impl Iterator<Item = usize>,
) -> Result<Value> {
    let mut l = ledger(s, instance)?;
    let deadline = now() + 120.;
    l["waiting"]
        .as_object_mut()
        .unwrap()
        .retain(|_, v| v.as_f64().is_some_and(|t| t > now()));
    for i in slots {
        l["waiting"][key(&d.saved, &d.windows[i])] = json!(deadline)
    }
    s.put("bindings.json", &l)?;
    Ok(l)
}
pub fn finish(
    s: &Store,
    mut l: Value,
    d: &Snapshot,
    rows: &[Value],
    extras: &[Value],
) -> Result<()> {
    for row in rows {
        if let Some(w) = row["slot"].as_u64().and_then(|i| d.windows.get(i as usize)) {
            let k = key(&d.saved, w);
            if row["binding"].is_object()
                && matches!(row["state"].as_str(), Some("open" | "reopened"))
                && (row["verification"].is_null() || row["verification"] == "verified")
            {
                l["slots"][&k] = row["binding"].clone();
                l["waiting"].as_object_mut().unwrap().remove(&k);
            } else {
                l["slots"].as_object_mut().unwrap().remove(&k);
                if !w.extra.contains_key("restore_pending")
                    && (l["waiting"].get(&k).is_some() || row["binding"].is_object())
                {
                    l["waiting"][&k] = json!(now() + 120.);
                }
            }
        }
    }
    for extra in extras {
        if let Some(addr) = extra["address"].as_str() {
            l["quarantine"][addr] = extra.clone()
        }
    }
    s.put("bindings.json", &l)
}
#[test]
fn adopted_windows_reenter_capture_but_parked_ones_stay_out() {
    let mut w = Window {
        address: "a".into(),
        pid: 42,
        class: "chromium".into(),
        workspace: 4,
        ..Default::default()
    };
    w.extra.insert("proc_identity".into(), json!("proc"));
    let mut l = json!({"quarantine":{"a":{"class":"chromium","pid":42,"process":"proc","parked_workspace":4}}});
    let mut v = vec![w.clone()];
    filter_parked(&l, &mut v);
    assert!(v.is_empty());
    w.workspace = 3;
    v.push(w.clone());
    filter_parked(&l, &mut v);
    assert_eq!(v.len(), 1);
    l["quarantine"]["a"]
        .as_object_mut()
        .unwrap()
        .remove("parked_workspace");
    filter_parked(&l, &mut v);
    assert!(v.is_empty());
    v.extend([
        w,
        Window {
            workspace: 3,
            class: "foot".into(),
            ..Default::default()
        },
    ]);
    filter_parked(&l, &mut v);
    assert_eq!(v.len(), 2);
}
pub fn receipt(s: &Store, v: &Value) -> Result<()> {
    s.put("last-thaw.json", v)?;
    let mut record = v.clone();
    if let Some(rows) = record["items"].as_array_mut() {
        for row in rows {
            if let Some(o) = row.as_object_mut() {
                o.remove("name");
                o.remove("binding");
            }
        }
    }
    record.as_object_mut().unwrap().remove("error");
    s.put(&format!("receipts/{:.6}.json", now()), &record)?;
    for path in s.list("receipts").into_iter().rev().skip(30) {
        if path
            .file_stem()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.parse::<f64>().is_ok())
        {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Independent of the autosave ring; retain the ten most recent attempts.
pub fn protect(s: &Store, d: &Snapshot) -> Result<std::path::PathBuf> {
    let name = format!("recovery/{:.6}.json", now());
    s.put(&name, d)?;
    for path in s.list("recovery").into_iter().rev().skip(10) {
        if path
            .file_stem()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.parse::<f64>().is_ok())
        {
            fs::remove_file(path)?;
        }
    }
    Ok(s.path(&name))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_restore_and_capture_are_scoped_and_instance_bound() {
        let path = std::env::temp_dir().join(format!("ft-policy-{}-{}", std::process::id(), now()));
        fs::create_dir(&path).unwrap();
        let s = Store::new(path.clone());
        configure(&s, "3,1,2,3").unwrap();
        assert_eq!(scope(&s, &[]).unwrap(), [1, 2, 3]);
        assert_eq!(scope(&s, &[8]).unwrap(), [8]);
        let d = || Snapshot {
            saved: "fixture".into(),
            name: None,
            extra: Default::default(),
            windows: (1..=9)
                .map(|workspace| Window {
                    workspace,
                    class: "foot".into(),
                    address: format!("a{workspace}"),
                    pid: 42,
                    extra: [("proc_identity".to_string(), json!("boot:42:1"))].into(),
                    ..Default::default()
                })
                .collect(),
        };
        let mut selected = d();
        prepare(&s, &mut selected, &[], "one").unwrap();
        assert_eq!(selected.windows.len(), 3);
        let l = begin(&s, "one", &selected, [0, 1].into_iter()).unwrap();
        let binding = json!({"pid":42,"process":"boot:42:1","address":"a9","class":"foot"});
        finish(
            &s,
            l,
            &selected,
            &[
                json!({"slot":0,"state":"open","binding":binding}),
                json!({"slot":1,"state":"reopened","verification":"failed","binding":binding}),
            ],
            &[binding],
        )
        .unwrap();
        for _ in 0..4 {
            let mut next = d();
            filter(&s, "one", &mut next.windows).unwrap();
            assert_eq!(next.windows.len(), 8);
            prepare(&s, &mut next, &[], "one").unwrap();
            assert!(next.windows[0].extra.contains_key("restore_binding"));
            assert!(next.windows[1].extra.contains_key("restore_pending"));
            assert!(!next.windows[1].extra.contains_key("restore_binding"));
            assert!(!next.windows[2].extra.contains_key("restore_pending"));
        }
        let mut next = d();
        filter(&s, "two", &mut next.windows).unwrap();
        assert_eq!(next.windows.len(), 9);
        prepare(&s, &mut next, &[], "two").unwrap();
        assert!(!next.windows[0].extra.contains_key("restore_binding"));
        let protected = protect(&s, &d()).unwrap();
        assert_eq!(
            freeze_thaw_core::store::read_snapshot(&protected)
                .unwrap()
                .windows
                .len(),
            9
        );
        s.set("bindings.json", "{").unwrap();
        assert!(prepare(&s, &mut d(), &[], "one").is_err());
        let _guard = lock(&s).unwrap();
        assert!(lock(&s).is_err());
        fs::remove_dir_all(path).unwrap();
    }
}

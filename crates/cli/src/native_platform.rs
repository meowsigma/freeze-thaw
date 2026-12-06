use super::{Snapshot, Store, Verb, load};
use anyhow::{Context, Result, bail};
use chrono::Local;
use freeze_thaw_core::{backend::Backend, status::write_status, store::save};
#[cfg(target_os = "macos")]
use freeze_thaw_macos::MacOs as Native;
#[cfg(windows)]
use freeze_thaw_windows::Windows as Native;
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn preview(
    store: &Store,
    selected: Option<&std::path::Path>,
    ws: &[i32],
    json: bool,
) -> Result<()> {
    anyhow::ensure!(ws.is_empty(), "virtual desktops are not supported (--ws)");
    let Some(path) = selected
        .map(std::path::Path::to_path_buf)
        .or_else(|| store.source())
    else {
        if json {
            println!(
                "{}",
                serde_json::json!({"source":null,"windows":[],"missing_monitors":[],"warnings":[]})
            );
        } else {
            println!("nothing frozen yet");
        }
        return Ok(());
    };
    let snapshot =
        load::<Snapshot>(&path).with_context(|| format!("invalid snapshot {}", path.display()))?;
    let plan = Native.build_thaw_plan(&snapshot.windows)?.preview(
        &path,
        &snapshot.saved,
        snapshot.name.as_deref(),
    );
    if json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        println!("Thaw preview: {}", path.display());
        for row in plan["windows"].as_array().into_iter().flatten() {
            println!(
                "{}: {} {}",
                row["action"].as_str().unwrap_or_default(),
                row["title"].as_str().unwrap_or_default(),
                row.get("launch")
                    .or_else(|| row.get("reason"))
                    .map_or(String::new(), ToString::to_string)
            );
        }
        for warning in plan["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
        {
            eprintln!("{warning}");
        }
    }
    Ok(())
}

pub fn run(verb: Verb, store: &Store, quiet: bool) -> Result<()> {
    let backend = Native;
    // Validate the restore source before an asynchronous permission prompt or
    // any state writes. Read-only preview never prompts.
    let restore = if let Verb::Thaw { ws, file, path, .. } = &verb {
        anyhow::ensure!(ws.is_empty(), "virtual desktops are not supported (--ws)");
        let Some(path) = file
            .clone()
            .or_else(|| path.clone())
            .or_else(|| store.source())
        else {
            println!("nothing frozen yet");
            return Ok(());
        };
        let snapshot = load::<Snapshot>(&path)
            .with_context(|| format!("invalid snapshot {}", path.display()))?;
        if snapshot.windows.is_empty() {
            println!("snapshot has no windows");
            return Ok(());
        }
        backend.prepare_restore()?;
        Some(snapshot)
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    match &verb {
        // A manual freeze may show the system consent prompt. Autosave must
        // remain noninteractive and simply fail without changing state.
        Verb::Freeze { .. } => backend.prepare_capture(true)?,
        Verb::Autosave => backend.prepare_capture(false)?,
        _ => {}
    }
    store.initialize()?;
    let now = Local::now();
    let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
    let capture = |name: Option<String>, scope: &[i32]| -> Result<Snapshot> {
        Ok(Snapshot {
            saved: now.format("%F %T").to_string(),
            name: name.filter(|s| !s.is_empty()),
            windows: backend.capture(&store.root, scope)?,
            extra: Default::default(),
        })
    };
    let message = match verb {
        Verb::Freeze { name, ws } => {
            let d = capture(name, &ws)?;
            if d.windows.is_empty() {
                "nothing to freeze (no windows)".into()
            } else {
                store.freeze(&d, now)?;
                format!("froze {} windows", d.windows.len())
            }
        }
        Verb::Autosave => {
            let d = capture(None, &[])?;
            let n = d.windows.len();
            if n == 0 {
                "no windows".into()
            } else if store.autosave(d, now)? {
                format!("autosaved {n} windows")
            } else {
                "autosave skipped".into()
            }
        }
        Verb::Thaw { .. } => {
            let s = restore.context("no validated restore snapshot")?;
            let (open, reopened, failures) =
                backend.execute_thaw(backend.build_thaw_plan(&s.windows)?)?;
            store.put("last-thaw.json", &json!({"at":epoch,"items":[]}))?;
            store.set("restore.log", &failures.join("\n"))?;
            for note in &failures {
                eprintln!("{note}");
            }
            format!(
                "thawed: {open} already open, {reopened} reopened, {} skipped or failed",
                failures.len()
            )
        }
        Verb::Status => {
            println!(
                "{}",
                write_status(store, &backend.windows()?, &backend.monitors()?, epoch)?
            );
            return Ok(());
        }
        Verb::Undo => store.undo()?,
        Verb::Use { file } => {
            store.select(&file)?;
            "updated selected snapshot".into()
        }
        Verb::Name { file, name } => {
            let file = store.safe(&file)?;
            let mut d = load::<Snapshot>(&file).context("invalid snapshot")?;
            let name = name
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(40)
                .collect::<String>();
            d.name = (!name.is_empty()).then_some(name);
            save(&file, &d)?;
            "updated snapshot name".into()
        }
        Verb::Seen => {
            store.clear("pending-thaw")?;
            String::new()
        }
        Verb::Login => bail!("desktop login notifications are only supported on Hyprland"),
        Verb::Show => unreachable!(),
    };
    write_status(store, &backend.windows()?, &backend.monitors()?, epoch)?;
    if !quiet && !message.is_empty() {
        println!("{message}");
    }
    Ok(())
}

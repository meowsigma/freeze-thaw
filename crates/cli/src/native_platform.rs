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

pub fn run(verb: Verb, store: &Store, quiet: bool) -> Result<()> {
    let backend = Native;
    // Prompt only for operations that actually control windows. Do not spawn
    // applications or write state if macOS has not granted Accessibility.
    if let Verb::Thaw { ws, .. } = &verb {
        anyhow::ensure!(ws.is_empty(), "virtual desktops are not supported (--ws)");
        backend.prepare_restore()?;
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
        Verb::Thaw { file, path, .. } => {
            let selected = file.or(path).or_else(|| store.source());
            let Some(path) = selected else {
                println!("nothing frozen yet");
                return Ok(());
            };
            let s = load::<Snapshot>(&path)
                .with_context(|| format!("invalid snapshot {}", path.display()))?;
            let (open, reopened, failures) = backend.restore(&s.windows)?;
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

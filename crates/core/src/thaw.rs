//! Shared read-only thaw decisions. Backends supply matching and platform launch commands.
use crate::model::Window;
use regex_lite::{Captures, Regex};
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};

pub enum Decision<T> {
    Retain(usize),
    Launch(T),
    Skip(String),
}
impl<T> Decision<T> {
    pub fn new(matched: Option<usize>, launch: impl FnOnce() -> Result<T, String>) -> Self {
        match matched {
            Some(i) => Self::Retain(i),
            None => match launch() {
                Ok(argv) => Self::Launch(argv),
                Err(reason) => Self::Skip(reason),
            },
        }
    }
}

/// Native desktops currently place windows only in the visible desktop/Space.
pub struct DesktopPlan {
    pub saved: Vec<Window>,
    pub baseline: Vec<Window>,
    pub decisions: Vec<Decision<Vec<String>>>,
}
impl DesktopPlan {
    pub fn build(
        saved: &[Window],
        baseline: Vec<Window>,
        matched: Vec<Option<usize>>,
        argv: impl Fn(&Window) -> Result<Vec<String>, String>,
    ) -> Self {
        let decisions = saved
            .iter()
            .zip(matched)
            .map(|(w, m)| {
                if w.title.trim().is_empty() {
                    Decision::Skip("skipped window without a readable title".into())
                } else {
                    Decision::new(m, || argv(w))
                }
            })
            .collect();
        Self {
            saved: saved.to_vec(),
            baseline,
            decisions,
        }
    }
    pub fn preview(&self, path: &Path, saved: &str, name: Option<&str>) -> Value {
        let windows: Vec<_> = self.saved.iter().zip(&self.decisions).map(|(w, decision)| {
            let mut row = json!({"workspace":w.workspace,"monitor":w.monitor_name,"at":w.at,
              "size":w.size,"class":w.class,"title":short_title(&w.title,64)});
            match decision {
                Decision::Retain(i) => {
                    let current = &self.baseline[*i];
                    row["action"] = json!("already_open");
                    row["current"] = json!({"workspace":current.workspace,"monitor":current.monitor_name,
                        "at":current.at,"size":current.size});
                }
                Decision::Launch(argv) => {
                    row["action"] = json!("will_relaunch");
                    row["launch"] = json!({"argv":argv.iter().map(|a|display_arg(a)).collect::<Vec<_>>()});
                }
                Decision::Skip(reason) => {
                    row["action"] = json!("cannot_relaunch");
                    row["reason"] = json!(reason);
                }
            }
            row
        }).collect();
        json!({"source":{"file":path,"saved":saved,"name":name},"windows":windows,
            "missing_monitors":[],"warnings":["Only the current desktop/Space is supported; tiling and active browser tabs are not restored"]})
    }
}

static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\b(?:[a-z][a-z0-9+.-]*://|data:)[^\s\x22'<>]+"#).unwrap());
pub fn url_caption(s: &str) -> String {
    let Some((scheme, rest)) = s.split_once(':') else {
        return "[URL]".into();
    };
    if let Some(rest) = rest.strip_prefix("//") {
        let host = rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .rsplit('@')
            .next()
            .unwrap_or_default();
        if let Some(host) = host.strip_prefix('[') {
            return host
                .split_once(']')
                .map_or_else(|| "[URL]".into(), |(h, _)| h.to_lowercase());
        }
        let host = host.split(':').next().unwrap_or_default();
        if !host.is_empty() {
            return host.to_lowercase();
        }
    }
    format!("{}:", scheme.to_ascii_lowercase())
}
pub fn short_title(s: &str, limit: usize) -> String {
    URL.replace_all(s, |c: &Captures| url_caption(&c[0]))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}
pub fn display_arg(s: &str) -> String {
    URL.replace_all(s, |c: &Captures| {
        let s = &c[0];
        if s.contains(['?', '#'])
            || s.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:"))
            || s.split_once("://")
                .is_some_and(|(_, a)| a.split('/').next().is_some_and(|a| a.contains('@')))
        {
            format!("<{}: redacted URL>", url_caption(s))
        } else {
            s.into()
        }
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_is_a_redacted_view_of_execution_decisions() {
        let w = |title: &str| Window {
            title: title.into(),
            ..Window::default()
        };
        let launch = Window {
            title: "Launch".into(),
            document_path: Some("/Users/example/private-plan.txt".into()),
            ..Window::default()
        };
        let plan = DesktopPlan::build(
            &[w("Keep"), launch, w("")],
            vec![w("Keep")],
            vec![Some(0), None, None],
            |window| {
                assert_eq!(window.title, "Launch");
                Ok(vec![
                    "example".into(),
                    "https://user:pass@example.test/?secret=yes".into(),
                ])
            },
        );
        let view = plan.preview(Path::new("example.json"), "", None);
        assert!(matches!(&plan.decisions[1], Decision::Launch(a) if a[1].contains("secret=yes")));
        assert_eq!(view["windows"][0]["action"], "already_open");
        assert_eq!(
            view["windows"][1]["launch"]["argv"],
            json!(["example", "<example.test: redacted URL>"])
        );
        assert_eq!(view["windows"][2]["action"], "cannot_relaunch");
        assert!(!view.to_string().contains("/Users/example/private-plan.txt"));
    }
}

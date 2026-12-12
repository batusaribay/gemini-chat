use std::path::{Path, PathBuf};

/// The model has no file access, so instruction files travel inside the prompt.
/// Nothing machine specific is hardcoded: a project AGENTS.md, a global file you
/// own, and an explicit path from config or a flag.
pub struct Loaded {
    pub path: PathBuf,
    pub text: String,
}

const MAX_BYTES: usize = 8 * 1024;

pub fn global_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("gemini-chat/instructions.md")
}

pub fn load(explicit: Option<&PathBuf>, use_project: bool) -> Vec<Loaded> {
    let mut sources = Vec::new();
    if use_project {
        sources.push(
            std::env::current_dir()
                .unwrap_or_default()
                .join("AGENTS.md"),
        );
    }
    sources.push(global_path());
    if let Some(path) = explicit {
        sources.push(expand(path));
    }

    let mut seen = Vec::new();
    let mut out = Vec::new();
    let mut budget = MAX_BYTES;
    for path in sources {
        if !path.is_file() {
            continue;
        }
        let Ok(canonical) = path.canonicalize() else {
            continue;
        };
        if seen.contains(&canonical) {
            continue;
        }
        seen.push(canonical);

        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let text = text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let text = if text.len() > budget {
            format!("{}\n[truncated]", &text[..budget])
        } else {
            text
        };
        budget = budget.saturating_sub(text.len());
        out.push(Loaded { path, text });
        if budget == 0 {
            break;
        }
    }
    out
}

pub fn preamble(loaded: &[Loaded]) -> Option<String> {
    if loaded.is_empty() {
        return None;
    }
    let body = loaded
        .iter()
        .map(|entry| entry.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(format!("Instructions from the user:\n\n{body}"))
}

fn expand(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => path.to_path_buf(),
    }
}

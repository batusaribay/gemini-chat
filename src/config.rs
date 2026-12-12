use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

const CONFIG_DIR: &str = "gemini-chat";

/// Everything is optional except a cookie, which may also come from
/// GEMINI_CHAT_COOKIE or the cookie file.
#[derive(Default)]
pub struct Config {
    pub browser: String,
    pub profile: String,
    pub markdown: Option<bool>,
    pub effort: Option<String>,
    pub instructions: Option<PathBuf>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub cookie_file: PathBuf,
    pub cookie: Option<String>,
}

fn base_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(CONFIG_DIR)
}

impl Config {
    pub fn load() -> Result<Self> {
        let base = dirs::config_dir()
            .context("no config directory")?
            .join(CONFIG_DIR);
        let mut cfg = Config {
            browser: "chrome".to_string(),
            profile: "Default".to_string(),
            cookie_file: base.join("cookies.txt"),
            ..Default::default()
        };
        let path = base.join("config.toml");
        if let Ok(text) = fs::read_to_string(&path) {
            for (key, value) in parse_pairs(&text) {
                match key.as_str() {
                    "browser" => cfg.browser = value,
                    "profile" => cfg.profile = value,
                    "account" => cfg.account = Some(value),
                    "model" => cfg.model = Some(value),
                    "markdown" => cfg.markdown = Some(value == "true" || value == "on"),
                    "effort" => cfg.effort = Some(value),
                    "instructions" => cfg.instructions = Some(PathBuf::from(value)),
                    "cookie_file" => cfg.cookie_file = PathBuf::from(value),
                    "cookie" => cfg.cookie = Some(value),
                    _ => {}
                }
            }
        }
        if let Ok(value) = std::env::var("GEMINI_CHAT_COOKIE") {
            cfg.cookie = Some(value);
        }
        Ok(cfg)
    }

    pub fn cookie_header(&self) -> Result<String> {
        if let Some(value) = &self.cookie {
            return Ok(normalize(value));
        }
        let text = fs::read_to_string(&self.cookie_file).with_context(|| {
            format!(
                "no cookie. Write the full Cookie header to {} (chmod 600) or set GEMINI_CHAT_COOKIE",
                self.cookie_file.display()
            )
        })?;
        let value = normalize(&text);
        if value.is_empty() {
            bail!("cookie file {} is empty", self.cookie_file.display());
        }
        Ok(value)
    }

    pub fn account_prefix(&self) -> String {
        match self.account.as_deref() {
            Some(slot) if !slot.is_empty() => format!("/u/{slot}"),
            _ => String::new(),
        }
    }

    /// Records which browser profile to re-import from when the stored token
    /// falls behind a rotation.
    pub fn remember_browser(&self, browser: &str, profile: &str) {
        let path = base_dir().join("config.toml");
        let mut lines: Vec<String> = std::fs::read_to_string(&path)
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default();
        for (key, value) in [("browser", browser), ("profile", profile)] {
            let entry = format!("{key} = \"{value}\"");
            match lines
                .iter_mut()
                .find(|line| line.trim_start().starts_with(&format!("{key} =")))
            {
                Some(line) => *line = entry,
                None => lines.push(entry),
            }
        }
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        let _ = std::fs::write(path, lines.join("\n") + "\n");
    }

    /// Persist rotated cookies (__Secure-1PSIDTS changes constantly) so the
    /// session outlives a single run.
    pub fn save_cookie(&self, cookie: &str) -> Result<()> {
        if let Some(parent) = self.cookie_file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&self.cookie_file, cookie)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.cookie_file, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}

fn normalize(text: &str) -> String {
    let text = text.trim();
    let text = text
        .strip_prefix("Cookie:")
        .or_else(|| text.strip_prefix("cookie:"))
        .unwrap_or(text);
    text.trim().to_string()
}

/// Minimal `key = "value"` reader, enough for a config with four keys and no
/// intent to grow into a full TOML parser.
fn parse_pairs(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            let value = value.trim().trim_matches('"').trim_matches('\'');
            Some((key.trim().to_string(), value.to_string()))
        })
        .collect()
}

/// Cookies are merged as name to value because order carries no meaning and
/// duplicates mean rot, not addition.
pub fn merge_cookies(base: &str, extra: &[(String, String)]) -> String {
    let mut map: BTreeMap<String, String> = base
        .split(';')
        .filter_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect();
    for (k, v) in extra {
        map.insert(k.clone(), v.clone());
    }
    map.into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

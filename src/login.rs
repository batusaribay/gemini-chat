use anyhow::{bail, Context, Result};
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use hmac::Hmac;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Cookies the browser would send to gemini.google.com. Anything else in the
/// jar is noise or another Google product's session.
const WANT: &[&str] = &[
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "NID",
    "AEC",
    "SEARCH_SAMESITE",
    "COMPASS",
    "__Secure-1PSID",
    "__Secure-1PSIDTS",
    "__Secure-1PAPISID",
    "__Secure-1PSIDCC",
    "__Secure-3PSID",
    "__Secure-3PSIDTS",
    "__Secure-3PAPISID",
    "__Secure-3PSIDCC",
    "OSID",
    "__Secure-OSID",
    "SIDCC",
];

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub fn import(browser: &str, profile: &str) -> Result<String> {
    let db = browser_dir(browser)?.join(profile).join("Cookies");
    if !db.exists() {
        bail!(
            "no cookie database at {}. Wrong browser or profile name?",
            db.display()
        );
    }
    let key = chrome_key()?;
    let rows = query(&db)?;
    let header = build_header(&rows, &key)?;
    if !header.contains("__Secure-1PSID=") {
        bail!(
            "no __Secure-1PSID cookie in the database; sign in to Gemini in that browser profile"
        );
    }
    Ok(header)
}

fn browser_dir(browser: &str) -> Result<PathBuf> {
    let config = dirs::config_dir().context("no config dir")?;
    let dir = match browser {
        "chrome" => config.join("google-chrome"),
        "chromium" => config.join("chromium"),
        "brave" => config.join("BraveSoftware/Brave-Browser"),
        other => bail!("unknown browser '{other}', use chrome, chromium or brave"),
    };
    Ok(dir)
}

/// Chrome on Linux encrypts cookies with a key held by the login keyring, and
/// Linux Chrome asks libsecret for it under the "Chrome Safe Storage" entry.
fn chrome_key() -> Result<Vec<u8>> {
    let out = Command::new("secret-tool")
        .args(["lookup", "application", "chrome"])
        .output()
        .context("run secret-tool (install libsecret)")?;
    if !out.status.success() {
        bail!("no 'Chrome Safe Storage' entry in the keyring; unlock it and retry");
    }
    let password = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if password.is_empty() {
        bail!("keyring returned an empty password");
    }
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2::<Hmac<Sha1>>(password.as_bytes(), b"saltysalt", 1, &mut key)
        .map_err(|e| anyhow::anyhow!("pbkdf2: {e}"))?;
    Ok(key.to_vec())
}

struct Row {
    name: String,
    host: String,
    encrypted: Vec<u8>,
    plain: String,
    accessed: i64,
}

fn query(db: &Path) -> Result<Vec<Row>> {
    let sql = "select name, host_key, hex(encrypted_value), value, last_access_utc \
               from cookies where host_key like '%google.com'";
    // Chrome keeps the database open, so read it directly first and fall back to
    // a copy when a write holds the lock.
    let direct = run_sqlite(db, sql);
    let raw = match direct {
        Some(text) => text,
        None => {
            let copy = std::env::temp_dir().join("gemini-chat-cookies.db");
            std::fs::copy(db, &copy).context("copy cookie database")?;
            let journal = db.with_file_name("Cookies-journal");
            if journal.exists() {
                let _ = std::fs::copy(
                    &journal,
                    copy.with_file_name("gemini-chat-cookies.db-journal"),
                );
            }
            run_sqlite(&copy, sql).context("read copied cookie database")?
        }
    };

    let mut rows = Vec::new();
    for line in raw.lines() {
        let mut parts = line.split('|');
        let (Some(name), Some(host), Some(hex), Some(plain), Some(access)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        if !WANT.contains(&name) {
            continue;
        }
        let encrypted = if hex.len() % 2 == 0 {
            decode_hex(hex.as_bytes()).unwrap_or_default()
        } else {
            Vec::new()
        };
        rows.push(Row {
            name: name.to_string(),
            host: host.to_string(),
            encrypted,
            plain: plain.to_string(),
            accessed: access.parse().unwrap_or(0),
        });
    }
    Ok(rows)
}

fn run_sqlite(db: &Path, sql: &str) -> Option<String> {
    let out = Command::new("sqlite3")
        .arg("-readonly")
        .arg(db)
        .arg(sql)
        .output()
        .ok()?;
    (out.status.success() && !out.stdout.is_empty())
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

fn build_header(rows: &[Row], key: &[u8]) -> Result<String> {
    let mut best: HashMap<&str, (u8, i64, String)> = HashMap::new();
    for row in rows {
        let value = if row.plain.is_empty() {
            match decrypt(&row.encrypted, key, &row.host) {
                Some(value) => value,
                None => continue,
            }
        } else {
            row.plain.clone()
        };
        if value.is_empty() {
            continue;
        }
        let rank = host_rank(&row.host);
        let name = WANT.iter().find(|n| **n == row.name).copied().unwrap();
        let better = match best.get(name) {
            None => true,
            Some((r, a, _)) => (rank, -row.accessed) < (*r, -*a),
        };
        if better {
            best.insert(name, (rank, row.accessed, value));
        }
    }
    Ok(WANT
        .iter()
        .filter_map(|name| best.get(name).map(|(_, _, v)| format!("{name}={v}")))
        .collect::<Vec<_>>()
        .join("; "))
}

/// Chrome stores a distinct OSID per Google host, so prefer the cookie the
/// browser would actually send to gemini.google.com.
fn host_rank(host: &str) -> u8 {
    if host == "gemini.google.com" {
        0
    } else if host.starts_with('.') && "gemini.google.com".ends_with(host) {
        1
    } else if host.ends_with("google.com") {
        2
    } else {
        3
    }
}

fn decrypt(blob: &[u8], key: &[u8], host: &str) -> Option<String> {
    if blob.len() < 4 || &blob[..3] != b"v10" && &blob[..3] != b"v11" {
        return None;
    }
    let iv = [b' '; 16];
    let mut buffer = blob[3..].to_vec();
    let plain = Aes128CbcDec::new_from_slices(key, &iv)
        .ok()?
        .decrypt_padded_mut::<Pkcs7>(&mut buffer)
        .ok()?;
    // v24 and newer prefix the plaintext with the SHA256 of the host key.
    let plain = if plain.len() > 32 && Sha256::digest(host.as_bytes())[..] == plain[..32] {
        &plain[32..]
    } else {
        plain
    };
    String::from_utf8(plain.to_vec()).ok()
}

fn decode_hex(bytes: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_host_wins() {
        assert!(host_rank("gemini.google.com") < host_rank(".google.com"));
        assert!(host_rank(".google.com") < host_rank("mail.google.com"));
    }

    #[test]
    fn hex_decoding_roundtrip() {
        assert_eq!(decode_hex(b"00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(decode_hex(b"0"), None);
    }
}

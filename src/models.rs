use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};

use crate::page::{self, Session};

const LIST_RPC: &str = "otAQ7b";

#[derive(Clone)]
pub struct Model {
    pub name: String,
    pub id: String,
    pub capacity: u64,
    pub capacity_field: u64,
}

impl Model {
    /// `x-goog-ext-525001261-jspb` selects the model on both batchexecute and
    /// StreamGenerate. Tier capacity lives at field 12 or 13.
    pub fn selection_header(&self) -> String {
        let tail = if self.capacity_field == 13 {
            format!("null,{}", self.capacity)
        } else {
            self.capacity.to_string()
        };
        format!(
            "[1,null,null,null,{:?},null,null,0,[4],null,null,{}]",
            self.id, tail
        )
    }
}

/// Fetches the account's model catalog. Free accounts usually expose one model,
/// paid ones several; the first entry is the default.
pub fn discover(client: &Client, session: &Session, prefix: &str) -> Result<Vec<Model>> {
    let url = format!("{}{}/_/BardChatUi/data/batchexecute", page::BASE, prefix);
    let freq = json!([[[LIST_RPC, "[]", null, "generic"]]]).to_string();
    let mut request = client
        .post(&url)
        .headers(page::page_headers(&session.cookie)?)
        .query(&[
            ("rpcids", LIST_RPC),
            ("source-path", "/app"),
            ("bl", session.bl.as_str()),
            ("hl", session.language.as_str()),
            ("f.sid", session.sid.as_str()),
            ("_reqid", "100000"),
            ("rt", "c"),
        ])
        .header(
            "Content-Type",
            "application/x-www-form-urlencoded;charset=utf-8",
        )
        .header(
            "x-goog-ext-525001261-jspb",
            "[1,null,null,null,null,null,null,null,[4]]",
        )
        .form(&[("f.req", freq.as_str()), ("at", session.at.as_str())]);
    if let Some(auth) = crate::rpc::sapisid_hash(&session.cookie) {
        request = request.header("Authorization", auth);
    }

    let resp = request.send().context("list models")?;
    let status = resp.status();
    let body = resp.text().context("read model list")?;
    if !status.is_success() {
        bail!("model list returned {status}");
    }

    let inner = find_rpc_payload(&body, LIST_RPC).context("model list payload missing")?;
    if std::env::var("GEMINI_CHAT_DEBUG").is_ok() {
        let head: String = inner.chars().take(1500).collect();
        eprintln!("models payload: {head}");
    }
    let models = parse_models(&inner)?;
    if std::env::var("GEMINI_CHAT_DEBUG").is_ok() {
        for model in &models {
            eprintln!(
                "model {} id {} capacity {} field {}",
                model.name, model.id, model.capacity, model.capacity_field
            );
        }
    }
    if models.is_empty() {
        bail!("account exposes no models");
    }
    Ok(models)
}

/// The body is a stream of length tokens and JSON arrays. Only the array
/// carrying ["wrb.fr", rpcid, "<inner json>"] matters.
fn find_rpc_payload(body: &str, rpcid: &str) -> Option<String> {
    for line in body.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if let Some(found) = search(&value, rpcid) {
            return Some(found);
        }
    }
    None
}

fn search(value: &Value, rpcid: &str) -> Option<String> {
    let arr = value.as_array()?;
    if arr.len() >= 3 && arr[0].as_str() == Some("wrb.fr") && arr[1].as_str() == Some(rpcid) {
        if let Some(inner) = arr[2].as_str() {
            return Some(inner.to_string());
        }
    }
    arr.iter().find_map(|child| search(child, rpcid))
}

/// body[15] is the model array, body[16] and body[17] are tier and capability
/// flags which decide the capacity pair sent with every request.
fn parse_models(inner: &str) -> Result<Vec<Model>> {
    let body: Vec<Value> = serde_json::from_str(inner).context("parse model payload")?;
    let tier = numbers(&body, 16);
    let flags = numbers(&body, 17);
    let (capacity, capacity_field) = compute_capacity(&tier, &flags);

    let mut models = Vec::new();
    for entry in array(&body, 15) {
        let id = entry.get(0).and_then(Value::as_str).unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let label = entry
            .get(11)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| entry.get(1).and_then(Value::as_str))
            .unwrap_or(id);
        if models.iter().any(|m: &Model| m.id == id) {
            continue;
        }
        models.push(Model {
            name: slug(label),
            id: id.to_string(),
            capacity,
            capacity_field,
        });
    }
    Ok(models)
}

fn compute_capacity(tier: &[u64], flags: &[u64]) -> (u64, u64) {
    let has = |list: &[u64], value: u64| list.contains(&value);
    if has(tier, 21) {
        (1, 13)
    } else if has(tier, 22) {
        (2, 13)
    } else if has(flags, 115) {
        (4, 12)
    } else if has(tier, 16) || has(flags, 106) {
        (3, 12)
    } else if has(tier, 8) || (!has(flags, 106) && has(flags, 19)) {
        (2, 12)
    } else {
        (1, 12)
    }
}

fn array(body: &[Value], index: usize) -> &[Value] {
    body.get(index)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn numbers(body: &[Value], index: usize) -> Vec<u64> {
    array(body, index)
        .iter()
        .filter_map(Value::as_u64)
        .collect()
}

fn slug(label: &str) -> String {
    let cleaned: Vec<String> = label
        .to_lowercase()
        .split_whitespace()
        .map(|word| word.to_string())
        .collect();
    let joined = cleaned.join("-");
    if joined.starts_with("gemini") {
        joined
    } else {
        format!("gemini-{joined}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_account_capacity() {
        assert_eq!(compute_capacity(&[], &[]), (1, 12));
    }

    #[test]
    fn plus_account_capacity_uses_field_thirteen() {
        assert_eq!(compute_capacity(&[22], &[]), (2, 13));
    }

    #[test]
    fn selection_header_adds_null_for_field_thirteen() {
        let model = Model {
            name: "gemini-auto".into(),
            id: "abc".into(),
            capacity: 2,
            capacity_field: 13,
        };
        assert!(model.selection_header().contains("null,2"));
    }
}

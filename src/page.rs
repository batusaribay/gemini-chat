use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue};

pub const BASE: &str = "https://gemini.google.com";

/// Reuse the installed Chrome version so the user agent and the client hints
/// agree with each other and with the browser that owns the cookies.
pub fn user_agent() -> String {
    static AGENT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    AGENT
        .get_or_init(|| {
            let version = dirs::config_dir()
                .map(|dir| dir.join("google-chrome/Last Version"))
                .and_then(|path| std::fs::read_to_string(path).ok())
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "131.0.0.0".to_string());
            format!(
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{version} Safari/537.36"
            )
        })
        .clone()
}

fn chrome_major() -> String {
    user_agent()
        .split("Chrome/")
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .unwrap_or("131")
        .to_string()
}

pub const INIT: &str = "/app?hl=en";
pub const GENERATE: &str = "/_/BardChatUi/data/assistant.lamda.BardFrontendService/StreamGenerate";

/// Values the page hands out. `at` is the XSRF token, `bl` is the build label
/// that changes every deploy, `sid` is the session id.
pub struct Session {
    pub at: String,
    pub bl: String,
    pub sid: String,
    pub language: String,
    pub cookie: String,
}

pub fn client() -> Result<Client> {
    Client::builder()
        .user_agent(user_agent())
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .context("build http client")
}

pub fn page_headers(cookie: &str) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "Accept-Language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    headers.insert("Origin", HeaderValue::from_static(BASE));
    headers.insert("Referer", HeaderValue::from_static(BASE));
    headers.insert("X-Same-Domain", HeaderValue::from_static("1"));
    let major = chrome_major();
    headers.insert(
        "Sec-Ch-Ua",
        HeaderValue::from_str(&format!(
            "\"Google Chrome\";v=\"{major}\", \"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"{major}\""
        ))?,
    );
    headers.insert("Sec-Ch-Ua-Mobile", HeaderValue::from_static("?0"));
    headers.insert("Sec-Ch-Ua-Platform", HeaderValue::from_static("\"Linux\""));
    headers.insert(
        "Cookie",
        HeaderValue::from_str(cookie).context("cookie header is not valid ASCII")?,
    );
    Ok(headers)
}

/// One page load is enough: it yields the tokens and rotates the short lived
/// __Secure-1PSIDTS cookie in the same response.
pub fn init(client: &Client, cookie: &str, prefix: &str) -> Result<Session> {
    let url = format!("{BASE}{prefix}{INIT}");
    let resp = client
        .get(&url)
        .headers(page_headers(cookie)?)
        .send()
        .context("open gemini app")?;

    let status = resp.status();
    let final_url = resp.url().clone();
    if final_url
        .host_str()
        .is_some_and(|host| host.ends_with("accounts.google.com"))
    {
        bail!(
            "cookies are not a signed-in session: Google redirected to sign-in. \
             Reload gemini.google.com in the browser, then run `gemini-chat login`"
        );
    }
    let mut cookie = cookie.to_string();
    let rotated: Vec<(String, String)> = resp
        .cookies()
        .map(|c| (c.name().to_string(), c.value().to_string()))
        .collect();
    if !rotated.is_empty() {
        cookie = super::config::merge_cookies(&cookie, &rotated);
    }

    let body = resp.text().context("read gemini app page")?;
    if !status.is_success() {
        bail!("gemini app returned {status}; cookies are probably expired");
    }

    let at = between(&body, "\"SNlM0e\":\"", "\"")
        .or_else(|| between(&body, "[\"SNlM0e\",\"", "\"]"))
        .context("SNlM0e not found; cookies are expired. If the browser is still signed in, run `gemini-chat login` again")?;
    let bl = between(&body, "\"cfb2h\":\"", "\"").unwrap_or_default();
    let sid = between(&body, "\"FdrFJe\":\"", "\"").unwrap_or_default();
    let language = between(&body, "\"TuX5Sd\":\"", "\"")
        .unwrap_or("en")
        .to_string();

    Ok(Session {
        at: at.to_string(),
        bl: bl.to_string(),
        sid: sid.to_string(),
        language,
        cookie,
    })
}

fn between<'a>(haystack: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let begin = haystack.find(start)? + start.len();
    let rest = &haystack[begin..];
    let len = rest.find(end)?;
    Some(&rest[..len])
}

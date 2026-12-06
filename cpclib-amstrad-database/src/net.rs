//! The HTTP client the catalogues share: polite (a pause between two requests to a host), with
//! cookies (a captcha or a challenge is a session), redirections followed by hand (an `Authorization`
//! header does not leave its host), the size of a download capped, the name a server gives a file.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::secrets::Secret;

/// The largest body kept (a demo is a disc image or a small zip).
const MAX_BODY: usize = 64 * 1024 * 1024;

/// How many redirections are followed.
const MAX_REDIRECTIONS: usize = 8;

/// The pause between two requests to a host, by host.
fn interval(host: &str) -> Duration {
    match host {
        // the API asks for a second between two requests
        "demozoo.org" | "api.pouet.net" | "www.pouet.net" => Duration::from_millis(1100),
        _ => Duration::from_millis(600),
    }
}

/// An answer.
#[derive(Clone, Debug)]
pub struct Response {
    /// The URL it came from, after the redirections.
    pub url: String,
    pub status: u16,
    /// Its `Content-Type`, without the parameters, in lower case.
    pub content_type: String,
    /// The name the server gives the file (`Content-Disposition`), without any folder.
    pub file_name: Option<String>,
    pub body: Vec<u8>,
}

impl Response {
    /// The body as text: UTF-8, else Latin-1 (the French sites).
    pub fn text(&self) -> String {
        match std::str::from_utf8(&self.body) {
            Ok(text) => text.to_owned(),
            Err(_) => encoding_rs::WINDOWS_1252.decode(&self.body).0.into_owned(),
        }
    }

    /// The body is a web page (by its type, else by its first bytes).
    pub fn is_web_page(&self) -> bool {
        self.content_type == "text/html"
            || self.content_type == "application/xhtml+xml"
            || (self.content_type.is_empty()
                || self.content_type == "text/plain"
                || self.content_type == "application/octet-stream")
                && looks_like_html(&self.body)
    }
}

/// The first bytes of `body` open a web page.
pub fn looks_like_html(body: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&body[..body.len().min(512)]).to_ascii_lowercase();
    let head = head.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("<html")
}

/// The HTTP client, shared by the windows (clone the `Arc`).
pub struct Client {
    agent: ureq::Agent,
    last: Mutex<HashMap<String, Instant>>,
}

impl Client {
    pub fn new() -> Arc<Self> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .timeout_write(Duration::from_secs(30))
            .user_agent(concat!("bemu/", env!("CARGO_PKG_VERSION"), " (+https://github.com/rgiot/bemu)"))
            .redirects(0)
            .try_proxy_from_env(true)
            .build();
        Arc::new(Self { agent, last: Mutex::new(HashMap::new()) })
    }

    /// Wait as the host wants, then note this request.
    fn throttle(&self, host: &str) {
        let wait = {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            // when this request may start: an interval after the previous one's start (which may
            // itself be in the future, if others are waiting)
            let start = last.get(host).map_or(now, |at| (*at + interval(host)).max(now));
            last.insert(host.to_owned(), start);
            start.saturating_duration_since(now)
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }

    /// GET `url`.
    pub fn get(&self, url: &str) -> Result<Response, String> {
        self.get_with(url, &[], None)
    }

    /// GET `url` with `headers`, and `secret` as `Authorization: Api-Key <secret>` (both only
    /// for the host of `url`: a redirection to another host loses them). An answer with an error
    /// status is an error.
    pub fn get_with(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        secret: Option<&Secret>,
    ) -> Result<Response, String> {
        let first = url::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
        let home = (first.scheme().to_owned(), first.host_str().unwrap_or_default().to_owned(), first.port_or_known_default());
        let mut current = first;
        for _ in 0..=MAX_REDIRECTIONS {
            if !matches!(current.scheme(), "http" | "https") {
                return Err(format!("{current}: not an HTTP address"));
            }
            let host = current.host_str().unwrap_or_default().to_owned();
            self.throttle(&host);
            let mut request = self.agent.get(current.as_str());
            // the headers and the key stay with the origin (scheme, host, port) they were given for
            let origin = (current.scheme().to_owned(), host.clone(), current.port_or_known_default());
            if origin == home {
                for (name, value) in headers {
                    request = request.set(name, value);
                }
                if let Some(secret) = secret {
                    request = request.set("Authorization", &format!("Api-Key {}", secret.expose()));
                }
            }
            let response = match request.call() {
                Ok(response) => response,
                Err(ureq::Error::Status(status, _)) => {
                    return Err(format!("{}: HTTP {status}", redacted(&current)))
                }
                // the kind of the error, not its text (which holds the whole address)
                Err(e) => return Err(format!("{}: {}", redacted(&current), e.kind())),
            };
            if (300..400).contains(&response.status()) {
                let location = response
                    .header("location")
                    .ok_or_else(|| format!("{}: redirected nowhere", redacted(&current)))?;
                current = current
                    .join(location)
                    .map_err(|e| format!("{}: bad redirection: {e}", redacted(&current)))?;
                continue;
            }
            let status = response.status();
            let content_type = response
                .content_type()
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let file_name = response.header("content-disposition").and_then(attachment_name);
            let final_url = response.get_url().to_owned();
            let mut body = Vec::new();
            let mut reader = response.into_reader().take(MAX_BODY as u64 + 1);
            reader
                .read_to_end(&mut body)
                .map_err(|e| format!("{}: {e}", redacted(&current)))?;
            if body.len() > MAX_BODY {
                return Err(format!("{}: more than {} MB", redacted(&current), MAX_BODY >> 20));
            }
            return Ok(Response { url: final_url, status, content_type, file_name, body });
        }
        Err(format!("{}: too many redirections", redacted(&current)))
    }

    /// POST `fields` to `url` as a form (same cookies as `get`); a redirection is followed with
    /// a GET. Added for CPC Power's captcha form.
    pub fn post_form(
        &self,
        url: &str,
        fields: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<Response, String> {
        let target = url::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
        if !matches!(target.scheme(), "http" | "https") {
            return Err(format!("{target}: not an HTTP address"));
        }
        self.throttle(target.host_str().unwrap_or_default());
        let mut request = self.agent.post(target.as_str());
        for (name, value) in headers {
            request = request.set(name, value);
        }
        let response = match request.send_form(fields) {
            Ok(response) => response,
            Err(ureq::Error::Status(status, _)) => {
                return Err(format!("{}: HTTP {status}", redacted(&target)))
            }
            Err(e) => return Err(format!("{}: {}", redacted(&target), e.kind())),
        };
        let status = response.status();
        if (300..400).contains(&status) {
            let location = response
                .header("location")
                .ok_or_else(|| format!("{}: redirected nowhere", redacted(&target)))?;
            let next = target
                .join(location)
                .map_err(|e| format!("{}: bad redirection: {e}", redacted(&target)))?;
            let same_host = next.host_str() == target.host_str();
            return self.get_with(next.as_str(), if same_host { headers } else { &[] }, None);
        }
        let content_type = response
            .content_type()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let file_name = response.header("content-disposition").and_then(attachment_name);
        let final_url = response.get_url().to_owned();
        let mut body = Vec::new();
        response
            .into_reader()
            .take(MAX_BODY as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|e| format!("{}: {e}", redacted(&target)))?;
        if body.len() > MAX_BODY {
            return Err(format!("{}: more than {} MB", redacted(&target), MAX_BODY >> 20));
        }
        Ok(Response { url: final_url, status, content_type, file_name, body })
    }
}

/// `url` without a query that could hold a key.
fn redacted(url: &url::Url) -> String {
    let mut url = url.clone();
    if url.query_pairs().any(|(name, _)| name.contains("key") || name.contains("token")) {
        url.set_query(Some("…"));
    }
    url.to_string()
}

/// The file name of a `Content-Disposition: attachment; filename=...` header, without any folder.
pub fn attachment_name(header: &str) -> Option<String> {
    let value = |name: &str| {
        let at = header.to_ascii_lowercase().find(name)?;
        let rest = header[at + name.len()..].trim_start();
        let rest = rest.strip_prefix('=')?.trim_start();
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split('"').next()?
        } else {
            rest.split(';').next()?.trim()
        };
        Some(value.to_owned())
    };
    let name = match value("filename*") {
        // filename*=UTF-8''name%20here
        Some(extended) => {
            let encoded = extended.rsplit('\'').next().unwrap_or(&extended);
            percent_decode(encoded)
        }
        None => value("filename")?,
    };
    let name = name.replace('\\', "/");
    let name = name.rsplit('/').next().unwrap_or_default().trim().to_owned();
    (!name.is_empty() && name != "." && name != "..").then_some(name)
}

/// `%XX` escapes decoded, as UTF-8.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A name that is safe to create in a folder: no folder, no control character.
pub fn safe_file_name(name: &str) -> String {
    let base = name.replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
    if cleaned.is_empty() {
        "download".to_owned()
    } else {
        cleaned
    }
}

/// `text` as a query parameter value (`application/x-www-form-urlencoded`).
pub fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_a_server_gives() {
        assert_eq!(attachment_name(r#"attachment; filename="Game (1990).dsk""#).as_deref(), Some("Game (1990).dsk"));
        assert_eq!(attachment_name("attachment; filename=a.zip").as_deref(), Some("a.zip"));
        assert_eq!(
            attachment_name("attachment; filename*=UTF-8''caf%C3%A9.dsk").as_deref(),
            Some("café.dsk")
        );
        // no folder from a server
        assert_eq!(attachment_name(r#"attachment; filename="../../x.zip""#).as_deref(), Some("x.zip"));
        assert_eq!(attachment_name("inline"), None);
    }

    #[test]
    fn a_name_is_safe_to_create() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("a:b*c.dsk"), "a_b_c.dsk");
        assert_eq!(safe_file_name("..."), "download");
        assert_eq!(safe_file_name(""), "download");
        assert_eq!(percent_decode("caf%C3%A9%20%zz"), "café %zz");
    }

    #[test]
    fn pages_and_latin1() {
        let page = Response {
            url: String::new(),
            status: 200,
            content_type: "application/octet-stream".into(),
            file_name: None,
            body: b"  <!DOCTYPE html><html>".to_vec(),
        };
        assert!(page.is_web_page());
        let latin = Response { body: vec![b'c', b'a', b'f', 0xe9], ..page };
        assert_eq!(latin.text(), "café");
    }
}

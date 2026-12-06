//! Following a link to a file: the pages that stand in front of it (scene.org's file page, a
//! catalogue's own page) are crossed, a page with nothing to download is told as such.

use crate::catalogue::Resolved;
use crate::net::{safe_file_name, Client, Response};

/// The extensions of what the emulator opens (and of the archives that hold it).
pub const FILE_EXTENSIONS: &[&str] = &[
    "zip", "7z", "rar", "gz", "tgz", "dsk", "hfe", "cpr", "sna", "cdt", "tzx", "bin", "bas",
];

/// How many pages are crossed before giving up.
const MAX_PAGES: u8 = 3;

/// The key of the file a link gives in the cache.
fn file_key(url: &str) -> String {
    format!("file:{}", rewrite(url))
}

/// The file `url` gave before, if the cache has it.
pub fn cached_file(url: &str) -> Option<Resolved> {
    let hit = crate::cache::get(&file_key(url), None)?;
    Some(Resolved::File { name: hit.name, bytes: hit.bytes })
}

/// Keep a file `url` gave, so that the next time costs nothing (anything else is not kept).
pub fn remember(url: &str, resolved: &Resolved) {
    if let Resolved::File { name, bytes } = resolved {
        crate::cache::put(&file_key(url), name, "", bytes);
    }
}

/// The file `url` gives, whatever stands in front of it (from the cache when it was fetched before).
pub fn follow(client: &Client, url: &str) -> Result<Resolved, String> {
    if let Some(hit) = cached_file(url) {
        return Ok(hit);
    }
    let resolved = follow_depth(client, url, 0)?;
    remember(url, &resolved);
    Ok(resolved)
}

fn follow_depth(client: &Client, url: &str, depth: u8) -> Result<Resolved, String> {
    let url = rewrite(url);
    if let Some(resolved) = crate::power::page(client, &url)? {
        return Ok(resolved);
    }
    if let Some(resolved) = crate::rulez::page(client, &url)? {
        return Ok(resolved);
    }
    let response = client.get(&url)?;
    if !response.is_web_page() {
        return Ok(file_of(&response));
    }
    if depth >= MAX_PAGES {
        return Ok(Resolved::Page { url: response.url });
    }
    match file_link(&response) {
        Some(link) => follow_depth(client, &link, depth + 1),
        None => Ok(Resolved::Page { url: response.url }),
    }
}

/// The address of the file for a page that is known to stand in front of one.
pub fn rewrite(url: &str) -> String {
    // scene.org: `/view/<path>` is the page of the file, `/get/<path>` the file (on a mirror)
    if let Some(rest) = url.strip_prefix("https://files.scene.org/view/") {
        return format!("https://files.scene.org/get/{rest}");
    }
    if let Some(rest) = url.strip_prefix("http://files.scene.org/view/") {
        return format!("https://files.scene.org/get/{rest}");
    }
    url.to_owned()
}

/// The file an answer is: its name from the server, else from the address.
pub fn file_of(response: &Response) -> Resolved {
    let name = response
        .file_name
        .clone()
        .or_else(|| {
            let path = url::Url::parse(&response.url).ok()?.path().to_owned();
            let last = path.rsplit('/').next().unwrap_or_default().to_owned();
            (!last.is_empty()).then(|| crate::net::percent_decode(&last))
        })
        .unwrap_or_else(|| "download".to_owned());
    Resolved::File { name: safe_file_name(&name), bytes: response.body.clone() }
}

/// The link of a web page that leads to a file: the first whose address ends with a known
/// extension (queries ignored), made absolute.
pub fn file_link(response: &Response) -> Option<String> {
    let html = scraper::Html::parse_document(&response.text());
    let anchors = scraper::Selector::parse("a[href]").ok()?;
    let base = url::Url::parse(&response.url).ok()?;
    html.select(&anchors)
        .filter_map(|a| a.value().attr("href"))
        .filter_map(|href| base.join(href).ok())
        .filter(|link| matches!(link.scheme(), "http" | "https"))
        .find(|link| {
            let path = link.path().to_ascii_lowercase();
            FILE_EXTENSIONS.iter().any(|ext| path.ends_with(&format!(".{ext}")))
        })
        .map(|link| link.to_string())
}

/// A page that sends the browser on to the download after a while: `<meta http-equiv="refresh">`,
/// a script that sets `location` (maybe in a `setTimeout`), a frame or a link of a download page.
/// The wait (at most 15 s) and the address, made absolute.
pub fn delayed_redirect(html: &str, base: &url::Url) -> Option<(std::time::Duration, url::Url)> {
    use std::time::Duration;
    let doc = scraper::Html::parse_document(html);
    let join = |text: &str| base.join(text.trim()).ok().filter(|u| matches!(u.scheme(), "http" | "https"));
    let capped = |seconds: f64| Duration::from_secs_f64(seconds.clamp(0.0, 15.0));
    // <meta http-equiv="refresh" content="5; url=...">
    if let Ok(selector) = scraper::Selector::parse("meta[http-equiv]") {
        for meta in doc.select(&selector) {
            if !meta.value().attr("http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh")) {
                continue;
            }
            let content = meta.value().attr("content").unwrap_or_default();
            let (delay, rest) = content.split_once([';', ',']).unwrap_or((content, ""));
            let rest = rest.trim();
            let target = rest
                .get(..4)
                .filter(|head| head.eq_ignore_ascii_case("url="))
                .map(|_| rest[4..].trim().trim_matches(['\'', '"']));
            if let Some(url) = target.and_then(join) {
                return Some((capped(delay.trim().parse().unwrap_or(0.0)), url));
            }
            // `content="5"`: no address, the page is loaded again (and answers the file this time)
            if rest.is_empty() {
                if let Ok(seconds) = delay.trim().parse::<f64>() {
                    return Some((capped(seconds), base.clone()));
                }
            }
        }
    }
    // a script: location.href = "..."; window.location = '...'; location.replace("...")
    if let Ok(selector) = scraper::Selector::parse("script") {
        for script in doc.select(&selector) {
            let code: String = script.text().collect();
            if let Some(found) = script_redirect(&code).and_then(|(ms, target)| join(&target).map(|u| (ms, u))) {
                return Some((capped(found.0 / 1000.0), found.1));
            }
        }
    }
    // a frame, or a link, of a download page
    for (tag, attr) in [("iframe[src]", "src"), ("a[href]", "href")] {
        let selector = scraper::Selector::parse(tag).ok()?;
        for element in doc.select(&selector) {
            let target = element.value().attr(attr).unwrap_or_default();
            if target.to_ascii_lowercase().contains("download") {
                if let Some(url) = join(target) {
                    return Some((Duration::ZERO, url));
                }
            }
        }
    }
    None
}

/// A last resort for a page that waits and then starts the download in a way `delayed_redirect`
/// does not read: any address quoted (or in an attribute) in the page whose path ends with a file
/// extension, or that speaks of a download (`download`, `telecharg`, `dl`), the wait being the
/// page's `setTimeout` (else 5 s, the usual one). The address of the page itself, an image, a
/// style or a script is not one.
pub fn loose_target(html: &str, base: &url::Url) -> Option<(std::time::Duration, url::Url)> {
    use std::time::Duration;
    let delay = html
        .find("setTimeout")
        .and_then(|from| {
            let text = &html[from..];
            // `, 5000)` closes the call
            text.match_indices(',').find_map(|(i, _)| {
                let rest = text[i + 1..].trim_start();
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                (!digits.is_empty() && rest[digits.len()..].trim_start().starts_with(')'))
                    .then(|| digits.parse::<f64>().ok())
                    .flatten()
            })
        })
        .map(|ms| Duration::from_secs_f64((ms / 1000.0).clamp(0.0, 15.0)))
        .unwrap_or(Duration::from_secs(5));
    let candidates = html.split(['\'', '"', '<', '>', ' ', '(', ')', '\n', '\t']).map(|t| t.trim().trim_end_matches(';')).filter(|t| !t.is_empty());
    for text in candidates {
        // an address, not a word (a function's name)
        if !text.contains(['/', '.', '?']) {
            continue;
        }
        let Ok(url) = base.join(&text.replace("&amp;", "&")) else { continue };
        if !matches!(url.scheme(), "http" | "https") || url == *base {
            continue;
        }
        let path = url.path().to_ascii_lowercase();
        let page_asset = ["css", "js", "png", "jpg", "jpeg", "gif", "ico", "svg", "woff", "woff2"];
        if page_asset.iter().any(|ext| path.ends_with(&format!(".{ext}"))) {
            continue;
        }
        let whole = url.as_str().to_ascii_lowercase();
        // the extension in the path, or ending a value of the query (`?file=game.dsk`)
        let file = FILE_EXTENSIONS.iter().any(|ext| {
            let dotted = format!(".{ext}");
            path.ends_with(&dotted)
                || url.query_pairs().any(|(_, value)| value.to_ascii_lowercase().ends_with(&dotted))
        });
        let talks = ["download", "telecharg", "/dl", "dl.php", "dl="].iter().any(|word| whole.contains(word));
        if file || talks {
            return Some((delay, url));
        }
    }
    None
}

/// The address a script sends the page to, and after how many milliseconds (a `setTimeout`'s).
fn script_redirect(code: &str) -> Option<(f64, String)> {
    const SETTERS: [&str; 7] = [
        "location.href", "location.replace(", "location.assign(", "window.location", "document.location",
        "window.open(", "location=",
    ];
    let at = SETTERS.iter().filter_map(|setter| code.find(setter)).min()?;
    // the first quoted string after it
    let rest = &code[at..];
    let open = rest.find(['\'', '"'])?;
    let quote = rest[open..].chars().next()?;
    let tail = &rest[open + 1..];
    let target = tail[..tail.find(quote)?].to_owned();
    // `setTimeout(function(){ ... }, 3000)` or `setTimeout("...", 3000)`
    let delay = code
        .find("setTimeout")
        .and_then(|from| {
            let text = &code[from..];
            let bytes = text.as_bytes();
            (0..bytes.len()).find_map(|i| {
                if bytes[i] != b',' {
                    return None;
                }
                let digits: String = text[i + 1..].trim_start().chars().take_while(char::is_ascii_digit).collect();
                let after = text[i + 1..].trim_start()[digits.len()..].trim_start();
                (!digits.is_empty() && after.starts_with(')')).then(|| digits.parse::<f64>().ok()).flatten()
            })
        })
        .unwrap_or(0.0);
    Some((delay, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, html: &str) -> Response {
        Response {
            url: url.to_owned(),
            status: 200,
            content_type: "text/html".into(),
            file_name: None,
            body: html.as_bytes().to_vec(),
        }
    }

    #[test]
    fn a_page_that_redirects_later_is_told_where_and_when() {
        let base = url::Url::parse("https://www.example.org/dir/page.php?x=1").unwrap();
        let (delay, target) = delayed_redirect(
            r#"<meta http-equiv="Refresh" content="4; URL='get.php?id=7'">"#,
            &base,
        )
        .unwrap();
        assert_eq!((delay.as_secs(), target.as_str()), (4, "https://www.example.org/dir/get.php?id=7"));
        let (delay, target) = delayed_redirect(
            "<script>setTimeout(function(){ window.location.href = '/dl/file.zip'; }, 3000);</script>",
            &base,
        )
        .unwrap();
        assert_eq!((delay.as_secs(), target.path()), (3, "/dl/file.zip"));
        // at once, in a script; a wait is capped
        let (delay, _) = delayed_redirect(r#"<script>location.replace("a.zip")</script>"#, &base).unwrap();
        assert_eq!(delay.as_secs(), 0);
        let (delay, _) = delayed_redirect(r#"<meta http-equiv=refresh content="99;url=/a.zip">"#, &base).unwrap();
        assert_eq!(delay.as_secs(), 15);
        // a frame of a download page, a page with nothing to follow
        let (_, target) = delayed_redirect(r#"<iframe src="extraZipDownload.php?x=2"></iframe>"#, &base).unwrap();
        assert_eq!(target.path(), "/dir/extraZipDownload.php");
        assert!(delayed_redirect("<p>nothing</p><script>var a = 1;</script>", &base).is_none());
        // not to a file: or javascript:
        assert!(delayed_redirect(r#"<script>location.href="javascript:void(0)"</script>"#, &base).is_none());
    }

    #[test]
    fn scene_org_pages_become_files() {
        assert_eq!(
            rewrite("https://files.scene.org/view/parties/2020/x.zip"),
            "https://files.scene.org/get/parties/2020/x.zip"
        );
        assert_eq!(rewrite("https://example.org/a.dsk"), "https://example.org/a.dsk");
    }

    #[test]
    fn a_page_leads_to_its_first_file() {
        let response = page(
            "https://example.org/prods/1/",
            r#"<a href="/about">about</a><a href="dl/game.ZIP?x=1">get</a><a href="other.dsk">o</a>"#,
        );
        assert_eq!(file_link(&response).as_deref(), Some("https://example.org/prods/1/dl/game.ZIP?x=1"));
        assert_eq!(file_link(&page("https://e.org/", "<a href=/a>a</a>")), None);
    }

    #[test]
    fn a_page_that_starts_the_download_in_its_own_way_is_found() {
        let base = url::Url::parse("https://www.example.org/dir/wait.php").unwrap();
        let html = r#"<html><link href="s.css"><body>Wait <script>
            setTimeout(function(){ startDownload('/files/get.php?id=7&file=game.dsk'); }, 4000);
            </script><img src="logo.png"></body></html>"#;
        let (delay, target) = loose_target(html, &base).unwrap();
        assert_eq!((delay.as_secs(), target.as_str()), (4, "https://www.example.org/files/get.php?id=7&file=game.dsk"));
        assert!(loose_target("<p>nothing <a href='/index.php'>home</a></p>", &base).is_none());
    }

    #[test]
    fn a_refresh_without_address_loads_the_page_again() {
        let base = url::Url::parse("https://www.cpc-power.com/telechargement.php").unwrap();
        let html = r#"<html><head><title>DOWNLOAD</title><meta http-equiv="refresh" content="5"></head><body>DOWNLOAD start in 5 seconds</body></html>"#;
        let (delay, target) = delayed_redirect(html, &base).unwrap();
        assert_eq!((delay.as_secs(), target), (5, base));
    }

    #[test]
    fn a_file_has_the_name_the_server_gives_else_the_addresss() {
        let mut response = page("https://e.org/files/My%20Game.dsk?x=1", "");
        response.content_type = "application/octet-stream".into();
        response.body = b"MV - CPC".to_vec();
        assert!(matches!(file_of(&response), Resolved::File { name, .. } if name == "My Game.dsk"));
        response.file_name = Some("served.zip".into());
        assert!(matches!(file_of(&response), Resolved::File { name, .. } if name == "served.zip"));
    }
}

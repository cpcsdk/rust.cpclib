//! Pouet as a [`Catalogue`].
//!
//! Pouet's JSON API (`https://api.pouet.net/v1/`, no key) has no platform filter and its search
//! is capped at 100 results with no paging (the `page` parameter is ignored), so:
//!
//! - a **text search** asks `search/prod/?q=<text>` once (the answer holds whole productions,
//!   platforms included), keeps the Amstrad CPC / Amstrad Plus ones, and pages them locally
//!   (the filtered list is remembered for the next pages);
//! - **browsing** (no text) reads Pouet's own list, filtered by the server on the platform:
//!   `https://www.pouet.net/prodlist.php?platform[]=Amstrad CPC&platform[]=Amstrad Plus&page=N`
//!   (HTML, parsed with `scraper`), one Pouet page of ids per window page;
//! - the **sheet** is `prod/?id=<id>` (JSON).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::catalogue::{Catalogue, Entry, Field, FieldKind, Link, Page, Query, Resolved, Sheet};
use crate::net::{encode, Client};

const API: &str = "https://api.pouet.net/v1";
const SITE: &str = "https://www.pouet.net";
/// Results per window page for a text search.
const PAGE_SIZE: usize = 20;
/// Pouet asks for a polite pace: at least this between two requests.
const PAUSE: Duration = Duration::from_millis(1100);

/// The platforms of Pouet that are the CPC.
const PLATFORMS: &[&str] = &["Amstrad CPC", "Amstrad Plus"];

/// The productions types of the form.
const TYPES: &[(&str, &str)] = &[
    ("", "All"),
    ("demo", "Demo"),
    ("intro", "Intro"),
    ("game", "Game"),
    ("musicdisk", "Music disk"),
    ("diskmag", "Disk mag"),
    ("slideshow", "Slideshow"),
    ("tool", "Tool"),
    ("cracktro", "Cracktro"),
    ("256b", "256 bytes"),
    ("512b", "512 bytes"),
    ("1k", "1k"),
    ("4k", "4k"),
    ("16k", "16k"),
    ("32k", "32k"),
    ("64k", "64k"),
    ("128b", "128 bytes"),
];

#[derive(Default)]
struct State {
    /// When the last request to Pouet was sent.
    last_request: Option<Instant>,
    /// The filtered results of the last text search: its key, its entries.
    search: Option<(String, Vec<Entry>)>,
}

pub struct PouetApi {
    client: Arc<Client>,
    state: Mutex<State>,
}

impl PouetApi {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client, state: Mutex::new(State::default()) }
    }

    /// The text at `url`, at most one request every [`PAUSE`].
    fn fetch(&self, url: &str) -> Result<String, String> {
        let wait = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let wait = state
                .last_request
                .map(|at| PAUSE.saturating_sub(now.duration_since(at)))
                .unwrap_or_default();
            state.last_request = Some(now + wait);
            wait
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        self.client.get(url).map(|response| response.text())
    }

    fn search_with(
        &self,
        fetch: &dyn Fn(&str) -> Result<String, String>,
        query: &Query,
        page: usize,
    ) -> Result<Page, String> {
        let kind = query.field("type");
        let text = query.text.trim();
        if text.is_empty() {
            let mut url = format!(
                "{SITE}/prodlist.php?platform%5B%5D={}&platform%5B%5D={}&page={}",
                encode(PLATFORMS[0]),
                encode(PLATFORMS[1]),
                page.saturating_add(1)
            );
            if !kind.is_empty() {
                url.push_str(&format!("&type%5B%5D={}", encode(kind)));
            }
            let (entries, more) = parse_prodlist(&fetch(&url)?);
            return Ok(Page { entries, number: page, more, total: None });
        }
        let key = format!("{kind}\u{0}{}", text.to_lowercase());
        let cached = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.search.as_ref().filter(|(k, _)| *k == key).map(|(_, entries)| entries.clone())
        };
        let all = match cached {
            Some(all) => all,
            None => {
                let body = fetch(&format!("{API}/search/prod/?q={}", encode(text)))?;
                let mut all = parse_search(&body)?;
                if !kind.is_empty() {
                    all.retain(|entry| entry.kind == kind);
                }
                self.state.lock().unwrap_or_else(|e| e.into_inner()).search = Some((key, all.clone()));
                all
            }
        };
        let start = page.saturating_mul(PAGE_SIZE);
        let entries: Vec<Entry> = all.iter().skip(start).take(PAGE_SIZE).cloned().collect();
        // no total: Pouet's search stops at 100 productions of all platforms, so the CPC ones
        // found are not all the CPC ones there are
        Ok(Page { entries, number: page, more: start.saturating_add(PAGE_SIZE) < all.len(), total: None })
    }
}

impl PouetApi {
    /// A link to the production's Demozoo page is replaced by the files Demozoo's API gives for it
    /// (the page itself is no use to the user). Without a Demozoo key, or when it fails, the link
    /// stays as it was.
    fn with_demozoo_files(&self, sheet: &mut Sheet) {
        let Some(at) = sheet.links.iter().position(|link| demozoo_production(&link.url).is_some()) else {
            return;
        };
        let Some(number) = demozoo_production(&sheet.links[at].url) else { return };
        let demozoo = crate::demozoo_api::DemozooApi::new(self.client.clone());
        let Ok(found) = demozoo.sheet(&number) else { return };
        let files: Vec<Link> = found
            .links
            .into_iter()
            .filter(|link| rank(&link.url) <= 1)
            .filter(|link| !sheet.links.iter().any(|known| known.url == link.url))
            .map(|link| Link { label: format!("Demozoo: {}", link.label), url: link.url })
            .collect();
        if files.is_empty() {
            return;
        }
        sheet.links.remove(at);
        sheet.links.extend(files);
        sheet.links.sort_by_key(|link| rank(&link.url));
    }
}

/// The number of a Demozoo production's page address.
fn demozoo_production(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://demozoo.org/productions/")?;
    let number = rest.trim_end_matches('/');
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then(|| number.to_owned())
}

impl Catalogue for PouetApi {
    fn name(&self) -> &'static str {
        "Pouet"
    }

    fn fields(&self) -> Vec<Field> {
        vec![Field { key: "type", label: "Type", kind: FieldKind::Choice(TYPES.to_vec()) }]
    }

    fn search(&self, query: &Query, page: usize) -> Result<Page, String> {
        self.search_with(&|url| self.fetch(url), query, page)
    }

    fn sheet(&self, id: &str) -> Result<Sheet, String> {
        let id = id.trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("not a Pouet id: {id:?}"));
        }
        let mut sheet = parse_sheet(&self.fetch(&format!("{API}/prod/?id={id}"))?)?;
        self.with_demozoo_files(&mut sheet);
        Ok(sheet)
    }

    fn resolve(&self, link: &Link) -> Result<Resolved, String> {
        crate::follow::follow(&self.client, &link.url)
    }

    /// The captcha is CPC Power's (a link of this catalogue led to its download page); the answer
    /// goes with the cookies of the session that got the captcha: this client's.
    fn answer(&self, captcha: &crate::catalogue::Captcha, answer: &str) -> Result<Resolved, String> {
        crate::power::CpcPower::new(self.client.clone()).answer(captcha, answer)
    }

    fn image(&self, url: &str) -> Result<Vec<u8>, String> {
        crate::cache::image(&self.client, url)
    }
}

// ---- JSON tolerance ----

/// A string or a number as text; anything else (null, false, objects) as nothing.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn field(value: &Value, key: &str) -> String {
    value.get(key).map(text_of).unwrap_or_default()
}

/// The items of an array, or the values of an object (Pouet gives maps keyed by id), else none.
fn items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        _ => Vec::new(),
    }
}

/// The names of the platforms of a production.
fn platform_names(prod: &Value) -> Vec<String> {
    prod.get("platforms")
        .map(|p| {
            items(p)
                .into_iter()
                .map(|item| match item {
                    Value::String(s) => s.trim().to_owned(),
                    other => field(other, "name"),
                })
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn is_cpc(prod: &Value) -> bool {
    platform_names(prod).iter().any(|name| PLATFORMS.iter().any(|p| p.eq_ignore_ascii_case(name)))
}

fn group_names(prod: &Value) -> Vec<String> {
    prod.get("groups")
        .map(|g| items(g).into_iter().map(|g| field(g, "name")).filter(|n| !n.is_empty()).collect())
        .unwrap_or_default()
}

fn entry_of(prod: &Value) -> Option<Entry> {
    let id = field(prod, "id");
    if id.is_empty() {
        return None;
    }
    Some(Entry {
        id,
        title: field(prod, "name"),
        authors: group_names(prod).join(", "),
        kind: field(prod, "type"),
        date: field(prod, "releaseDate"),
    })
}

/// The CPC / Plus productions of an answer of `search/prod/`, by title.
pub fn parse_search(body: &str) -> Result<Vec<Entry>, String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("Pouet: bad JSON: {e}"))?;
    let results = match json.get("results") {
        Some(results) => results,
        None if json.get("success").is_some() => return Ok(Vec::new()),
        None => return Err("Pouet: the search failed".to_owned()),
    };
    let mut seen = BTreeSet::new();
    let mut entries: Vec<Entry> = items(results)
        .into_iter()
        .filter(|prod| is_cpc(prod))
        .filter_map(entry_of)
        .filter(|entry| seen.insert(entry.id.clone()))
        .collect();
    entries.sort_by_cached_key(|entry| (entry.title.to_lowercase(), entry.id.parse::<u64>().unwrap_or(0)));
    Ok(entries)
}

/// The sheet of an answer of `prod/`.
pub fn parse_sheet(body: &str) -> Result<Sheet, String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("Pouet: bad JSON: {e}"))?;
    let prod = json.get("prod").filter(|p| p.is_object()).ok_or("Pouet: no such production")?;
    let id = field(prod, "id");

    let mut authors = group_names(prod);
    let mut roles = Vec::new();
    for credit in prod.get("credits").map(items).unwrap_or_default() {
        let nick = credit.get("user").map(|u| field(u, "nickname")).unwrap_or_default();
        if nick.is_empty() {
            continue;
        }
        let role = field(credit, "role");
        if !role.is_empty() {
            roles.push(format!("{role}: {nick}"));
        }
        if !authors.contains(&nick) {
            authors.push(nick);
        }
    }

    let mut description = Vec::new();
    let party = prod.get("party").map(|p| field(p, "name")).unwrap_or_default();
    if !party.is_empty() {
        let year = field(prod, "party_year");
        let compo = field(prod, "party_compo_name");
        let place = field(prod, "party_place");
        let mut line = party;
        if !year.is_empty() && year != "0" {
            line.push(' ');
            line.push_str(&year);
        }
        if !compo.is_empty() {
            line.push_str(&format!(", {compo}"));
        }
        if !place.is_empty() && place != "0" {
            line.push_str(&format!(" (#{place})"));
        }
        description.push(line);
    }
    if !roles.is_empty() {
        description.push(roles.join("; "));
    }

    let screenshot = Some(field(prod, "screenshot")).filter(|s| s.starts_with("http"));

    Ok(Sheet {
        title: field(prod, "name"),
        authors,
        date: field(prod, "releaseDate"),
        kind: field(prod, "type"),
        platforms: platform_names(prod),
        description: description.join("\n"),
        screenshot,
        more_screenshots: Vec::new(),
        page_url: Some(format!("{SITE}/prod.php?which={id}")),
        links: links_of(prod, &id),
    })
}

/// How early a link is offered: files first, pages, then videos and the like.
fn rank(url: &str) -> u8 {
    let Ok(parsed) = url::Url::parse(url) else { return 3 };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    if crate::follow::FILE_EXTENSIONS.iter().any(|ext| path.ends_with(&format!(".{ext}"))) {
        return 0;
    }
    if host == "files.scene.org"
        || host.ends_with("cpcrulez.fr") && path.contains("download")
        || host.ends_with("cpc-power.com")
    {
        return 1;
    }
    if host.contains("youtube.") || host == "youtu.be" || host.contains("vimeo.") || host.contains("pouet.net") {
        return 4;
    }
    2
}

/// Whether a download link of type `label` is no file to open: a video (YouTube and the like), a
/// minisite, a source code.
fn not_a_file(label: &str, url: &str) -> bool {
    let label = label.to_ascii_lowercase();
    if ["youtube", "video", "vimeo", "minisite", "source"].iter().any(|word| label.contains(word)) {
        return true;
    }
    let host = url::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    host.contains("youtube.") || host == "youtu.be" || host.contains("vimeo.")
}

fn links_of(prod: &Value, id: &str) -> Vec<Link> {
    let mut links: Vec<Link> = Vec::new();
    let mut push = |label: String, url: String| {
        let url = url.trim().to_owned();
        if url.starts_with("http") && !links.iter().any(|l| l.url == url) {
            links.push(Link { label, url });
        }
    };
    if !not_a_file("", &field(prod, "download")) {
        push("Download".to_owned(), field(prod, "download"));
    }
    for item in prod.get("downloadLinks").map(items).unwrap_or_default() {
        let label = field(item, "type");
        // nothing to run: a video, the production's minisite, its source code
        if not_a_file(&label, &field(item, "link")) {
            continue;
        }
        push(if label.is_empty() { "Link".to_owned() } else { label }, field(item, "link"));
    }
    let numbered = |key: &str| Some(field(prod, key)).filter(|v| !v.is_empty() && v != "0");
    if let Some(n) = numbered("demozoo") {
        push("Demozoo".to_owned(), format!("https://demozoo.org/productions/{n}/"));
    }
    if let Some(n) = numbered("csdb") {
        push("CSDb".to_owned(), format!("https://csdb.dk/release/?id={n}"));
    }
    if let Some(n) = numbered("zxdemo") {
        push("ZXDemo".to_owned(), format!("https://zxdemo.org/item.php?id={n}"));
    }
    if !id.is_empty() {
        push("Pouet".to_owned(), format!("{SITE}/prod.php?which={id}"));
    }
    // stable: the order Pouet gives holds inside a rank
    links.sort_by_key(|link| rank(&link.url));
    links
}

// ---- the HTML list ----

/// The productions of a page of `prodlist.php`, and whether another page follows.
pub fn parse_prodlist(html: &str) -> (Vec<Entry>, bool) {
    use scraper::{Html, Selector};
    let doc = Html::parse_document(html);
    let (Ok(row), Ok(prod), Ok(kind), Ok(group), Ok(date), Ok(next)) = (
        Selector::parse("tr"),
        Selector::parse("span.prod a[href]"),
        Selector::parse("span.typei"),
        Selector::parse("a[href^=\"groups.php\"]"),
        Selector::parse("td.date"),
        Selector::parse("div.nextpage a"),
    ) else {
        return (Vec::new(), false);
    };
    let mut entries = Vec::new();
    for tr in doc.select(&row) {
        let Some(a) = tr.select(&prod).next() else { continue };
        let href = a.value().attr("href").unwrap_or_default();
        let id: String = href
            .split("which=")
            .nth(1)
            .unwrap_or_default()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if id.is_empty() {
            continue;
        }
        let groups: Vec<String> = tr
            .select(&group)
            .map(|g| g.text().collect::<String>().trim().to_owned())
            .filter(|g| !g.is_empty())
            .collect();
        entries.push(Entry {
            id,
            title: a.text().collect::<String>().trim().to_owned(),
            authors: groups.join(", "),
            kind: tr
                .select(&kind)
                .next()
                .and_then(|k| k.value().attr("title"))
                .unwrap_or_default()
                .to_owned(),
            // the first date is the release's
            date: tr.select(&date).next().map(|d| d.text().collect::<String>().trim().to_owned()).unwrap_or_default(),
        });
    }
    (entries, doc.select(&next).next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const SEARCH: &str = include_str!("../tests/fixtures/pouet/search_batman.json");
    const PROD: &str = include_str!("../tests/fixtures/pouet/prod_88554.json");
    const PROD_YT: &str = include_str!("../tests/fixtures/pouet/prod_72968.json");
    const LIST: &str = include_str!("../tests/fixtures/pouet/prodlist.html");

    fn api() -> PouetApi {
        PouetApi::new(Client::new())
    }

    #[test]
    fn search_keeps_only_the_cpc() {
        let entries = parse_search(SEARCH).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "56761");
        assert_eq!(entries[0].title, "Batman Forever");
        assert_eq!(entries[0].authors, "Batman Group");
        assert_eq!(entries[0].kind, "demo");
        assert_eq!(entries[0].date, "2011-03-15");
    }

    #[test]
    fn search_tolerates_odd_json() {
        assert!(parse_search("not json").is_err());
        assert!(parse_search(r#"{"error":true}"#).is_err());
        assert_eq!(parse_search(r#"{"success":true}"#).unwrap(), vec![]);
        // platforms as an array, as strings, missing, false; ids as numbers
        let body = r#"{"success":true,"results":{
            "1":{"id":1,"name":"A","platforms":[{"name":"Amstrad Plus"}],"groups":false},
            "2":{"id":"2","name":"B","platforms":["Amstrad CPC"],"type":7},
            "3":{"id":"3","name":"C","platforms":false},
            "4":{"id":"4","name":"D"},
            "5":{"name":"no id","platforms":["Amstrad CPC"]}}}"#;
        let entries = parse_search(body).unwrap();
        assert_eq!(entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(entries[1].kind, "7");
    }

    #[test]
    fn the_sheet() {
        let sheet = parse_sheet(PROD).unwrap();
        assert_eq!(sheet.title, "Can Robots Take Control?");
        assert_eq!(sheet.kind, "demo");
        assert_eq!(sheet.date, "2021-04-15");
        assert_eq!(sheet.platforms, ["Amstrad CPC"]);
        assert_eq!(&sheet.authors[..2], ["benediction", "Arkos"]);
        assert!(sheet.authors.contains(&"voxy".to_owned()));
        assert!(sheet.description.contains("Revision 2021"));
        assert!(sheet.description.contains("Graphics: voxy"));
        assert_eq!(
            sheet.screenshot.as_deref(),
            Some("https://content.pouet.net/files/screenshots/00088/00088554.gif")
        );
        // the file first, the video last
        assert_eq!(sheet.links[0].label, "Download");
        assert!(sheet.links[0].url.starts_with("https://files.scene.org/view/"));
        assert_eq!(sheet.links.iter().filter(|l| l.url == sheet.links[0].url).count(), 1);
        assert_eq!(sheet.links.last().unwrap().label, "Pouet");
        assert!(sheet.links.iter().all(|l| l.label != "youtube"), "videos are not offered");
        assert!(sheet.links.iter().any(|l| l.url == "https://demozoo.org/productions/292331/"));
    }

    #[test]
    fn a_sheet_with_a_direct_file_and_a_video() {
        let sheet = parse_sheet(PROD_YT).unwrap();
        assert!(sheet.links[0].url.ends_with("TheDoctor-Cookie.zip"));
        assert!(sheet.screenshot.unwrap().ends_with(".jpg"));
    }

    #[test]
    fn a_bad_sheet_is_an_error() {
        assert!(parse_sheet(r#"{"error":true}"#).is_err());
        assert!(parse_sheet("<html>").is_err());
        assert!(api().sheet("12; drop").is_err());
    }

    #[test]
    fn the_list() {
        let (entries, more) = parse_prodlist(LIST);
        assert!(more);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, "107415");
        assert_eq!(entries[0].title, "Nebula");
        assert_eq!(entries[0].authors, "Impact");
        assert_eq!(entries[0].kind, "demo");
        assert_eq!(entries[0].date, "november 2026");
        assert_eq!(entries[1].kind, "16k");
        assert_eq!(parse_prodlist("<html></html>"), (vec![], false));
    }

    #[test]
    fn browsing_asks_the_server_for_the_platforms_and_the_page() {
        let urls = RefCell::new(Vec::new());
        let fetch = |url: &str| {
            urls.borrow_mut().push(url.to_owned());
            Ok(LIST.to_owned())
        };
        let mut query = Query::default();
        query.fields.insert("type".into(), "demo".into());
        let page = api().search_with(&fetch, &query, 2).unwrap();
        assert_eq!(page.number, 2);
        assert!(page.more);
        assert_eq!(page.entries.len(), 3);
        let url = urls.borrow()[0].clone();
        assert!(url.contains("platform%5B%5D=Amstrad+CPC&platform%5B%5D=Amstrad+Plus"), "{url}");
        assert!(url.contains("page=3") && url.contains("type%5B%5D=demo"), "{url}");
    }

    /// 45 productions from Pouet, one in two on the CPC.
    fn many() -> String {
        let results: Vec<String> = (1..=90)
            .map(|i| {
                let platform = if i % 2 == 0 { "Amstrad CPC" } else { "Commodore 64" };
                format!(r#""{i}":{{"id":"{i}","name":"P{i:03}","type":"demo","platforms":{{"1":{{"name":"{platform}"}}}}}}"#)
            })
            .collect();
        format!(r#"{{"success":true,"results":{{{}}}}}"#, results.join(","))
    }

    #[test]
    fn a_text_search_pages_the_filtered_results_with_one_request() {
        let calls = RefCell::new(Vec::new());
        let body = many();
        let fetch = |url: &str| {
            calls.borrow_mut().push(url.to_owned());
            Ok(body.clone())
        };
        let api = api();
        let query = Query { text: "p & q".into(), ..Query::default() };
        let first = api.search_with(&fetch, &query, 0).unwrap();
        assert_eq!(first.entries.len(), 20);
        assert!(first.more);
        assert_eq!(first.total, None, "the search is cut at 100: no total to claim");
        assert_eq!(first.entries[0].title, "P002");
        let second = api.search_with(&fetch, &query, 1).unwrap();
        assert_eq!(second.entries[0].title, "P042");
        let third = api.search_with(&fetch, &query, 2).unwrap();
        assert_eq!(third.entries.len(), 5);
        assert!(!third.more);
        assert!(api.search_with(&fetch, &query, 9).unwrap().entries.is_empty());
        assert_eq!(calls.borrow().len(), 1);
        assert!(calls.borrow()[0].ends_with("search/prod/?q=p+%26+q"), "{:?}", calls.borrow());
        // another query asks again
        let other = Query { text: "other".into(), ..Query::default() };
        api.search_with(&fetch, &other, 0).unwrap();
        assert_eq!(calls.borrow().len(), 2);
    }

    #[test]
    fn a_failing_request_is_an_error_not_a_panic() {
        let fetch = |_: &str| Err::<String, _>("HTTP 503".to_owned());
        let query = Query { text: "x".into(), ..Query::default() };
        assert_eq!(api().search_with(&fetch, &query, 0).unwrap_err(), "HTTP 503");
    }

    #[test]
    #[ignore = "network"]
    fn pouet_smoke() {
        let api = api();
        let query = Query { text: "batman".into(), ..Query::default() };
        let page = api.search(&query, 0).unwrap();
        let entry = page.entries.iter().find(|e| e.id == "56761").expect("Batman Forever");
        let sheet = api.sheet(&entry.id).unwrap();
        assert_eq!(sheet.title, "Batman Forever");
        assert!(!sheet.links.is_empty());
        let browse = api.search(&Query::default(), 0).unwrap();
        assert!(!browse.entries.is_empty() && browse.more);
        if let Some(url) = &sheet.screenshot {
            assert!(!api.image(url).unwrap().is_empty());
        }
    }

    #[test]
    fn videos_minisites_and_sources_are_not_files() {
        assert!(not_a_file("youtube", "https://youtu.be/x"));
        assert!(not_a_file("", "https://www.youtube.com/watch?v=x"));
        assert!(not_a_file("Minisite", "https://example.org/"));
        assert!(not_a_file("source code", "https://example.org/src.zip"));
        assert!(!not_a_file("demo", "https://files.scene.org/view/x.zip"));
    }

    #[test]
    fn a_power_captcha_is_answered_through_pouet_too() {
        let api = PouetApi::new(Client::new());
        let error = api
            .answer(&crate::catalogue::Captcha { image: Vec::new(), state: "{}".into() }, "x")
            .unwrap_err();
        assert!(!error.contains("no captcha"), "{error}");
    }
}

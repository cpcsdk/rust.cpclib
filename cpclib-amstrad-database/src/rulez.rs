//! CPCRulez (cpcrulez.fr) as a [`Catalogue`], through the pages the RulezCharge ROM uses on the M4,
//! on `m4.cpcrulez.fr` since RulezCharge 0.9b3m4 (0.9b2 asked `cpcrulez.fr/m4/`, a 404 since): the
//! emulator runs the ROM against a stand-in server (`tests/rulezcharge.rs`) and asserts the requests
//! it makes, which are these:
//!
//! * search: `GET /index.php?w=aa&s=<text>` answers `*NN*` then records of 234 bytes (the first is blank):
//!   the id, a space, the name in 64 characters, the description (`category > details`), padded
//!   with backquotes or spaces. A blank record ends the list;
//! * details: `GET /index.php?i=<id>` answers 182 bytes: a code (9 characters), the date (10), the notes;
//! * download: `GET /index.php?d=001<id>`, the file name is in `Content-Disposition`. `001` is the
//!   first disc or side, `002` the second; the notes have the cylinders of each (`60 Cyls/60 Cyls`).
//!
//! In plain HTTP, as the CPC asks: the certificate of that server is its own (January 2027).
//!
//! When they do not answer the search goes to `DSKapi.php`, the text the site's authors give for the
//! RulezCharge database of disc images: `GET /DSKapi.php?s=<text>` answers, for each file found,
//! seven fields: 1 a control signature (`*01*`), 2 the text `RulezCharge`, 3 the date and time of the
//! file, 4 the file name (`name.zip`), 5 the number of downloads, 6 the comment (file info), 7 the
//! code of the download. What the code downloads from is not known: `/RulezCharge/index.php?download=<code>`
//! is a 404 (January 2027).
//!
//! The site asks a browser check (Cloudflare) of the clients it does not know: it is told as an
//! error that starts with `challenge:`, nothing is done to cross it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::catalogue::{Catalogue, Entry, Link, Page, Query, Resolved, Sheet};
use crate::net::{encode, Client, Response};

const HOME: &str = "https://cpcrulez.fr";
/// The pages of RulezCharge (the M4's).
const M4_PAGES: &str = "http://m4.cpcrulez.fr/index.php";
const RECORD: usize = 234;
const NAME: usize = 64;
const DETAILS: usize = 182;

/// How many productions a window page shows (`DSKapi.php` answers a search whole).
const PAGE: usize = 20;

pub struct CpcRulez {
    client: Arc<Client>,
    /// What the last searches found, by download code: the sheet is made of it (the API has no
    /// page of a file).
    records: Mutex<HashMap<String, DskRecord>>,
    /// The last search and what it found, to page it without asking again.
    last: Mutex<Option<(String, Vec<DskRecord>)>>,
    /// The names the M4 search found, by id: the details page has none.
    m4_titles: Mutex<HashMap<String, String>>,
}

impl CpcRulez {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client, records: Mutex::new(HashMap::new()),
            last: Mutex::new(None),
            m4_titles: Mutex::new(HashMap::new()),
        }
    }
}

/// A file of `DSKapi.php`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DskRecord {
    /// The date and time of the file.
    pub stamp: String,
    /// `name.zip`.
    pub file: String,
    pub downloads: u64,
    /// The comment (file info).
    pub info: String,
    /// What the download address is made of.
    pub code: String,
}

/// The address of a search of `DSKapi.php`.
pub fn api_url(text: &str) -> String {
    format!("{HOME}/DSKapi.php?s={}", encode(text.trim()))
}

/// The address of the download of `code`.
pub fn api_download_url(code: &str) -> String {
    format!("{HOME}/RulezCharge/index.php?download={}", encode(code.trim()))
}

/// Whether `line` is the control signature that opens a record (`*01*`).
fn is_signature(line: &str) -> bool {
    let line = line.trim();
    line.len() >= 3
        && line.starts_with('*')
        && line.ends_with('*')
        && line[1..line.len() - 1].chars().all(|c| c.is_ascii_digit())
}

/// The files of an answer of `DSKapi.php`. The real answer is a field a line: `*01*` once at the top
/// (the control signature), then for each file six lines: `RulezCharge`, the date and time, the
/// file name, the number of downloads, the comment, the code of the download. A record a line, its
/// fields separated by tabs (what this reader first assumed), is read too.
pub fn parse_api(text: &str) -> Vec<DskRecord> {
    let record = |fields: &[&str]| DskRecord {
        stamp: fields[0].trim().to_owned(),
        file: fields[1].trim().to_owned(),
        downloads: fields[2].trim().parse().unwrap_or(0),
        info: fields[3].trim().to_owned(),
        code: fields[4].trim().to_owned(),
    };
    let lines: Vec<&str> = text.lines().map(|line| line.trim_end_matches('\r')).collect();
    let mut records = Vec::new();
    for line in &lines {
        // a record a line: [signature, name, date, file, downloads, info, code]
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() >= 7 && is_signature(fields[0]) {
            records.push(record(&fields[2..7]));
        }
    }
    if records.is_empty() {
        let mut at = 0;
        while at < lines.len() {
            // a record starts with the word RulezCharge; the six lines of a record follow the word
            if lines[at].trim().eq_ignore_ascii_case("RulezCharge") && at + 6 <= lines.len() {
                records.push(record(&lines[at + 1..at + 6]));
                at += 6;
            } else {
                at += 1;
            }
        }
    }
    records.into_iter().filter(|r| !r.code.is_empty() && !r.file.is_empty()).collect()
}

/// The address of a search (the protocol has no paging: every search is one page).
pub fn search_url(text: &str) -> String {
    format!("{M4_PAGES}?w=aa&s={}", encode(text.trim()))
}

pub fn details_url(id: &str) -> String {
    format!("{M4_PAGES}?i={}", encode(id))
}

pub fn download_url(id: &str) -> String {
    side_url(id, 1)
}

/// The download of a disc, or a side, of the entry `id`: the first is 1.
pub fn side_url(id: &str, side: usize) -> String {
    format!("{M4_PAGES}?d={side:03}{}", encode(id))
}

/// How many discs or sides the notes of an entry say it has (`60 Cyls/60 Cyls/Extended DSK`): one at least.
fn sides(notes: &str) -> usize {
    notes.to_ascii_lowercase().split('/').filter(|part| part.trim_end().ends_with("cyls")).count().clamp(1, 9)
}

/// The id of the entry a download address (`?d=001<id>`) is for.
pub fn id_of_download(url: &str) -> Option<String> {
    let rest = url.split("?d=").nth(1)?.split('&').next()?;
    let id = if rest.starts_with("00") { rest.get(3..).unwrap_or_default() } else { rest };
    (!id.is_empty()).then(|| id.to_owned())
}

/// Text as UTF-8, else as Latin-1 (the site is French).
fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => latin1(bytes),
    }
}

fn latin1(bytes: &[u8]) -> String {
    encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
}

fn clean(bytes: &[u8]) -> String {
    let text = latin1(bytes);
    text.trim_matches(|c: char| c == '`' || c == '\0' || c.is_whitespace()).to_owned()
}

/// The text of an answer is the browser check of the site.
pub fn is_challenge(body: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&body[..body.len().min(64 * 1024)]);
    // the page of the check itself: not the snippet Cloudflare adds to ordinary pages (the
    // loop of redirections and the refusals of the check are `explain`'s)
    head.contains("<title>Just a moment") || head.contains("/cdn-cgi/challenge-platform/h/")
}

fn challenge(what: &str) -> String {
    format!(
        "challenge: cpcrulez.fr asks a browser check (Cloudflare) that the emulator cannot answer ({what}); \
         open the site in a browser to get the file"
    )
}

/// An error of the client that is the site's browser check (a loop of redirections with a cookie,
/// or a refusal).
fn explain(error: String) -> String {
    if error.contains("too many redirections") || error.contains("HTTP 403") || error.contains("HTTP 503") {
        challenge(&error)
    } else {
        error
    }
}

fn get(client: &Client, url: &str) -> Result<Response, String> {
    let response = client.get(url).map_err(explain)?;
    if is_challenge(&response.body) {
        return Err(challenge(url));
    }
    Ok(response)
}

/// The entries of a search answer. Short or odd buffers give what is there.
pub fn parse_search(body: &[u8]) -> Vec<Entry> {
    if body.len() < 4 || body[0] != b'*' {
        return Vec::new();
    }
    let mut entries = Vec::new();
    for record in body[4..].chunks(RECORD).skip(1) {
        let Some(space) = record.iter().position(|&b| b == b' ') else { break };
        let id = clean(&record[..space]);
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
            break;
        }
        let rest = &record[space + 1..];
        let (name, description) = rest.split_at(rest.len().min(NAME));
        let description = clean(description);
        let kind = description.split('>').next().unwrap_or_default().trim().to_owned();
        entries.push(Entry {
            id,
            title: clean(name),
            authors: String::new(),
            kind,
            date: String::new(),
        });
    }
    entries
}

/// `(date, notes)` of a details answer.
pub fn parse_details(body: &[u8]) -> (String, String) {
    let body = &body[..body.len().min(DETAILS)];
    let date = body.get(9..19).map(clean).unwrap_or_default();
    let notes = body.get(19..).map(clean).unwrap_or_default();
    (date, notes)
}

/// What fetches an address: the client, or a test's.
type Fetch<'a> = &'a dyn Fn(&str) -> Result<Vec<u8>, String>;

/// The id of an entry of the M4 pages (the others are `DSKapi.php` codes).
const M4: &str = "m4:";

impl CpcRulez {
    /// A page of the productions `query` finds: the M4 pages of RulezCharge, else `DSKapi.php`.
    fn search_with(&self, fetch: Fetch, query: &Query, page: usize) -> Result<Page, String> {
        let text = query.text.trim().to_owned();
        match self.search_m4(fetch, &text, page) {
            Ok(found) => Ok(found),
            // the browser check is not crossed by another page
            Err(error) if error.starts_with("challenge:") => Err(error),
            // the error of the pages, if the API fails too
            Err(error) => self.search_api(fetch, text, page).map_err(|other| if other.starts_with("challenge:") { other } else { error }),
        }
    }

    /// The search of `DSKapi.php`.
    fn search_api(&self, fetch: Fetch, text: String, page: usize) -> Result<Page, String> {
        // the API answers a search whole: asked once, paged here
        let cached = self
            .last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(asked, _)| *asked == text)
            .map(|(_, found)| found.clone());
        let found = match cached {
            Some(found) => found,
            None => {
                let found = parse_api(&decode(&fetch(&api_url(&text))?));
                let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
                records.extend(found.iter().map(|record| (record.code.clone(), record.clone())));
                *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some((text, found.clone()));
                found
            }
        };
        let entries = found
            .iter()
            .skip(page * PAGE)
            .take(PAGE)
            .map(|record| Entry {
                id: record.code.clone(),
                title: record.file.trim_end_matches(".zip").trim_end_matches(".ZIP").to_owned(),
                authors: String::new(),
                kind: record.info.clone(),
                date: record.stamp.clone(),
            })
            .collect();
        Ok(Page { entries, number: page, more: found.len() > (page + 1) * PAGE, total: Some(found.len()) })
    }

    /// The search of the M4 pages: one page, the ids marked as theirs.
    fn search_m4(&self, fetch: Fetch, text: &str, page: usize) -> Result<Page, String> {
        if page > 0 {
            return Ok(Page { number: page, ..Page::default() });
        }
        let mut entries = parse_search(&fetch(&search_url(text))?);
        let mut titles = self.m4_titles.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &mut entries {
            titles.insert(entry.id.clone(), entry.title.clone());
            entry.id = format!("{M4}{}", entry.id);
        }
        drop(titles);
        let total = Some(entries.len());
        Ok(Page { entries, number: 0, more: false, total })
    }

    /// The sheet of an entry: made of the record of `DSKapi.php`, or the details page of the M4.
    fn sheet_with(&self, fetch: Fetch, id: &str) -> Result<Sheet, String> {
        if let Some(id) = id.strip_prefix(M4) {
            let (date, notes) = parse_details(&fetch(&details_url(id))?);
            let title = self.m4_titles.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned();
            let links = match sides(&notes) {
                1 => vec![Link { label: "CPCRulez".to_owned(), url: download_url(id) }],
                count => (1..=count).map(|side| Link { label: format!("CPCRulez {side}/{count}"), url: side_url(id, side) }).collect(),
            };
            return Ok(Sheet {
                title: title.unwrap_or_else(|| id.to_owned()),
                date,
                description: notes,
                platforms: vec!["Amstrad CPC".to_owned()],
                links,
                ..Sheet::default()
            });
        }
        let record = self
            .records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| "this file is not in the last searches: search again".to_owned())?;
        Ok(Sheet {
            title: record.file.trim_end_matches(".zip").trim_end_matches(".ZIP").to_owned(),
            date: record.stamp.clone(),
            description: format!("{}\n\n{} downloads", record.info, record.downloads).trim().to_owned(),
            platforms: vec!["Amstrad CPC".to_owned()],
            links: vec![Link { label: record.file.clone(), url: api_download_url(&record.code) }],
            ..Sheet::default()
        })
    }
}

impl Catalogue for CpcRulez {
    fn name(&self) -> &'static str {
        "CPCRulez"
    }

    fn search(&self, query: &Query, page: usize) -> Result<Page, String> {
        self.search_with(&|url| get(&self.client, url).map(|response| response.body), query, page)
    }

    fn sheet(&self, id: &str) -> Result<Sheet, String> {
        self.sheet_with(&|url| get(&self.client, url).map(|response| response.body), id)
    }

    fn resolve(&self, link: &Link) -> Result<Resolved, String> {
        crate::follow::follow(&self.client, &link.url)
    }

    fn image(&self, url: &str) -> Result<Vec<u8>, String> {
        crate::cache::image(&self.client, url)
    }
}

fn on_rulez(url: &str) -> Option<url::Url> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    (host == "cpcrulez.fr" || host.ends_with(".cpcrulez.fr")).then_some(url)
}

/// A page of cpcrulez.fr that stands in front of a file (the catalogue's own), followed as the
/// catalogue does: `None` for any other address.
pub fn page(client: &Client, url: &str) -> Result<Option<Resolved>, String> {
    let Some(parsed) = on_rulez(url) else { return Ok(None) };
    let response = get(client, parsed.as_str())?;
    if !response.is_web_page() {
        if response.body.is_empty() {
            return Err(format!(
                "CPCRulez: {parsed} answered an empty file: the download address may not be the right one"
            ));
        }
        return Ok(Some(crate::follow::file_of(&response)));
    }
    // a page: its first link to a file, once
    if let Some(link) = crate::follow::file_link(&response) {
        if on_rulez(&link).is_some() || link != response.url {
            let next = get(client, &link)?;
            if !next.is_web_page() {
                return Ok(Some(crate::follow::file_of(&next)));
            }
        }
    }
    Ok(Some(Resolved::Page { url: response.url }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &[u8] = include_bytes!("../tests/fixtures/rulez/search_reply.bin");
    const EMPTY: &[u8] = include_bytes!("../tests/fixtures/rulez/search_empty.bin");
    const DETAILS_BIN: &[u8] = include_bytes!("../tests/fixtures/rulez/details.bin");
    const CHALLENGE: &[u8] = include_bytes!("../tests/fixtures/rulez/challenge.html");

    #[test]
    fn the_real_api_answer_gives_every_file() {
        const REAL: &str = include_str!("../tests/fixtures/rulez/dskapi_horny.txt");
        let found = parse_api(REAL);
        assert!(found.len() >= 3, "{found:?}");
        assert_eq!(found[0].file, "Horny_Bytes_Lovers.zip");
        assert_eq!(found[0].stamp, "2026-04-05 08:21:49");
        assert_eq!(found[0].downloads, 145);
        assert_eq!(found[0].info, "First presented at the Revision 2026 demoparty.");
        assert_eq!(found[0].code, "UoOlpZ6Q");
        assert_eq!(found[1].file, "Horny_Bytes_Lovers-464_version.zip");
        assert_eq!(found[1].code, "UoOlpZ6R");
        assert_eq!(found[2].code, "UoOlpZ6S");
        // a record a line, tab-separated
        let tabbed = "*01*\tRulezCharge\t2024-05-01 12:00:00\tbatman.zip\t42\tBatman, DSK 40 cyls\tab12cd\n";
        assert_eq!(parse_api(tabbed)[0].code, "ab12cd");
        // nothing, or noise
        assert!(parse_api("").is_empty());
        assert!(parse_api("<html>nothing</html>\nno\tsignature\there").is_empty());
        assert_eq!(api_url(" fred x "), "https://cpcrulez.fr/DSKapi.php?s=fred+x");
    }

    #[test]
    fn the_roms_pages_are_searched_and_the_api_when_they_do_not_answer() {
        let rulez = CpcRulez::new(Client::new());
        let query = |text: &str| Query { text: text.into(), ..Query::default() };
        let pages = |url: &str| -> Result<Vec<u8>, String> {
            assert!(url.contains("/index.php?w=aa&s=test"), "{url}");
            Ok(SEARCH.to_vec())
        };
        let page = rulez.search_with(&pages, &query("test"), 0).unwrap();
        assert!(!page.entries.is_empty());
        assert!(page.entries.iter().all(|e| e.id.starts_with("m4:")));
        let details = |url: &str| { assert!(url.contains("/index.php?i="), "{url}"); Ok(DETAILS_BIN.to_vec()) };
        let sheet = rulez.sheet_with(&details, &page.entries[0].id).unwrap();
        assert_eq!(sheet.links.len(), 1);
        assert!(sheet.links[0].url.contains("/index.php?d=001"), "{}", sheet.links[0].url);
        // the browser check is not worked around
        let blocked = |_: &str| -> Result<Vec<u8>, String> { Err(challenge("x")) };
        assert!(rulez.search_with(&blocked, &query("other"), 0).unwrap_err().starts_with("challenge:"));
        // the pages fail (not the browser check): the API's answer, with its own ids and download address
        let api = |url: &str| -> Result<Vec<u8>, String> {
            if url.contains("/index.php") {
                return Err("HTTP 500".into());
            }
            assert!(url.contains("DSKapi.php?s=fred"), "{url}");
            Ok(b"*01*\tRulezCharge\t2024-05-01 12:00:00\tfred.zip\t3\tFred\tab12\n".to_vec())
        };
        let page = rulez.search_with(&api, &query("fred"), 0).unwrap();
        assert_eq!(page.entries[0].id, "ab12");
        let sheet = rulez.sheet_with(&|_| unreachable!(), "ab12").unwrap();
        assert!(sheet.links[0].url.contains("RulezCharge/index.php?download=ab12"));
        // nothing answers: why the pages did not
        let down = |url: &str| -> Result<Vec<u8>, String> { Err(if url.contains("/index.php") { "pages" } else { "api" }.into()) };
        assert_eq!(rulez.search_with(&down, &query("down"), 0).unwrap_err(), "pages");
    }

    #[test]
    fn each_side_has_its_link() {
        let rulez = CpcRulez::new(Client::new());
        // North & South, as the site answered in January 2027
        let mut answer = b"b77957   2006-10-1260 Cyls/60 Cyls/Extended DSK".to_vec();
        answer.resize(DETAILS, b' ');
        let sheet = rulez.sheet_with(&|_| Ok(answer.clone()), "m4:11323").unwrap();
        let urls: Vec<&str> = sheet.links.iter().map(|link| link.url.as_str()).collect();
        assert_eq!(urls, ["http://m4.cpcrulez.fr/index.php?d=00111323", "http://m4.cpcrulez.fr/index.php?d=00211323"]);
        assert_eq!(id_of_download(urls[1]).as_deref(), Some("11323"));
        assert_eq!(sides("40 tracks"), 1);
    }

    #[test]
    fn urls_are_the_roms() {
        assert_eq!(search_url("test"), "http://m4.cpcrulez.fr/index.php?w=aa&s=test");
        assert_eq!(search_url(" a b&c "), "http://m4.cpcrulez.fr/index.php?w=aa&s=a+b%26c");
        assert_eq!(details_url("42424"), "http://m4.cpcrulez.fr/index.php?i=42424");
        assert_eq!(download_url("42424"), "http://m4.cpcrulez.fr/index.php?d=00142424");
        assert_eq!(id_of_download("http://m4.cpcrulez.fr/index.php?d=00142424").as_deref(), Some("42424"));
    }

    #[test]
    fn search_reply_is_parsed() {
        let entries = parse_search(SEARCH);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "42424");
        assert_eq!(entries[0].title, "Test_Game_(2026)__BEMU");
        assert_eq!(entries[0].kind, "Gaming related stuff");
        assert_eq!(entries[1].title, "Café_Demo");
        assert!(parse_search(EMPTY).is_empty());
    }

    #[test]
    fn odd_buffers_do_not_panic() {
        for len in 0..SEARCH.len().min(600) {
            let _ = parse_search(&SEARCH[..len]);
        }
        assert!(parse_search(b"").is_empty());
        assert!(parse_search(b"<html>").is_empty());
        for len in 0..DETAILS_BIN.len() {
            let _ = parse_details(&DETAILS_BIN[..len]);
        }
    }

    #[test]
    fn details_are_parsed() {
        let (date, notes) = parse_details(DETAILS_BIN);
        assert_eq!(date, "2026-10-26");
        assert_eq!(notes, "Made for bemu's test/ Extended DSK/40 Cyls");
    }

    #[test]
    fn the_browser_check_is_told() {
        assert!(is_challenge(CHALLENGE));
        assert!(!is_challenge(SEARCH));
        assert!(explain("x: too many redirections".into()).starts_with("challenge:"));
        assert_eq!(explain("x: HTTP 404".into()), "x: HTTP 404");
    }

    #[test]
    fn other_hosts_are_not_ours() {
        let client = Client::new();
        assert_eq!(page(&client, "https://example.org/f/1").unwrap(), None);
        assert!(on_rulez("https://cpcrulez.fr/f/109k7").is_some());
        assert!(on_rulez("https://evilcpcrulez.fr/").is_none());
    }
}

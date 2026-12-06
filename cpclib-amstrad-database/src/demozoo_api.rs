//! Demozoo as a [`Catalogue`], through its JSON API (<https://demozoo.org/api/v1/>), which needs
//! an API key (`Authorization: Api-Key <key>`, see [`crate::secrets`]).
//!
//! The API has no text search (`title=` is an exact match, `ordering=` is ignored) and pages of
//! 100. So the productions of the Amstrad CPC (platform 36) and Amstrad Plus (61) platforms,
//! about 1400, are listed once per type (a dozen requests, kept for the run), then searched,
//! sorted (newest first) and paged here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Deserializer};

use crate::catalogue::{
    Catalogue, Entry, Field, FieldKind, Link, Page, Query, Resolved, SecretNeed, Sheet,
};
use crate::follow::FILE_EXTENSIONS;
use crate::net::Client;
use crate::secrets::{self, Secret};

const API: &str = "https://demozoo.org/api/v1";

/// Amstrad CPC and Amstrad Plus.
const PLATFORMS: &str = "platform=36&platform=61";

/// Results per page of the window.
const PAGE_SIZE: usize = 50;

/// More pages than that are never asked for (the API gives 100 per page).
const MAX_API_PAGES: usize = 40;

pub struct DemozooApi {
    client: Arc<Client>,
    /// The whole list per value of the type field.
    lists: Mutex<HashMap<String, Arc<Vec<Entry>>>>,
}

impl DemozooApi {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client, lists: Mutex::new(HashMap::new()) }
    }

    fn key(&self) -> Result<Secret, String> {
        secrets::get("demozoo").ok_or_else(|| {
            "needs-key: Demozoo needs an API key (get one at https://demozoo.org/account/)"
                .to_owned()
        })
    }

    fn get_json(&self, url: &str, key: &Secret) -> Result<String, String> {
        match self.client.get_with(url, &[("Accept", "application/json")], Some(key)) {
            Ok(response) => Ok(response.text()),
            // a key the site refuses is a key to ask for again
            Err(error) if error.ends_with("HTTP 401") || error.ends_with("HTTP 403") => {
                secrets::forget("demozoo");
                Err(format!("needs-key: Demozoo refused the API key ({error})"))
            }
            Err(error) => Err(error),
        }
    }

    /// Every production of the type `kind` (a value of the type field), newest first.
    fn list(&self, kind: &str) -> Result<Arc<Vec<Entry>>, String> {
        if let Some(list) = self.lists.lock().ok().and_then(|l| l.get(kind).cloned()) {
            return Ok(list);
        }
        // the whole list takes about fourteen requests a second apart: kept a day on disk
        let cache_key = format!("demozoo-list:{kind}");
        let day = std::time::Duration::from_secs(24 * 3600);
        if let Some(entries) = crate::cache::get(&cache_key, Some(day))
            .and_then(|hit| serde_json::from_slice::<Vec<Entry>>(&hit.bytes).ok())
            .filter(|entries| !entries.is_empty())
        {
            let list = Arc::new(entries);
            if let Ok(mut lists) = self.lists.lock() {
                lists.insert(kind.to_owned(), list.clone());
            }
            return Ok(list);
        }
        let key = self.key()?;
        let mut url = format!("{API}/productions/?{PLATFORMS}{}", type_filter(kind));
        let mut entries = Vec::new();
        let mut complete = false;
        for _ in 0..MAX_API_PAGES {
            let (mut found, next, _) = parse_results(&self.get_json(&url, &key)?)?;
            entries.append(&mut found);
            match next {
                None => {
                    complete = true;
                    break;
                }
                // only follow what stays on the API (a proxy may say http for https)
                Some(next) => {
                    let next = next.replacen("http://demozoo.org/", "https://demozoo.org/", 1);
                    if !next.starts_with("https://demozoo.org/api/") {
                        return Err(format!("Demozoo: the list goes on at {next}, which is not its API"));
                    }
                    url = next;
                }
            }
        }
        // a list cut short is not kept as the whole one
        if !complete {
            return Err("Demozoo: more pages than the limit; the list is not complete".to_owned());
        }
        sort_newest_first(&mut entries);
        if let Ok(json) = serde_json::to_vec(&entries) {
            crate::cache::put(&cache_key, "", "application/json", &json);
        }
        let list = Arc::new(entries);
        if let Ok(mut lists) = self.lists.lock() {
            lists.insert(kind.to_owned(), list.clone());
        }
        Ok(list)
    }
}

/// The query parameters for a value of the type field.
fn type_filter(kind: &str) -> String {
    match kind {
        "" => String::new(),
        "music" | "graphics" => format!("&supertype={kind}"),
        id if id.bytes().all(|b| b.is_ascii_digit()) => format!("&production_type={id}"),
        _ => String::new(),
    }
}

fn sort_newest_first(entries: &mut [Entry]) {
    // dates are `YYYY`, `YYYY-MM` or `YYYY-MM-DD` (or nothing): newest first, the undated last
    entries.sort_by(|a, b| match (a.date.is_empty(), b.date.is_empty()) {
        (true, true) => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        _ => b.date.cmp(&a.date).then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
    });
}

impl Catalogue for DemozooApi {
    fn name(&self) -> &'static str {
        "Demozoo"
    }

    fn fields(&self) -> Vec<Field> {
        vec![Field {
            key: "type",
            label: "Type",
            kind: FieldKind::Choice(vec![
                ("", "all"),
                ("1", "demo"),
                ("4", "intro"),
                ("13", "cracktro"),
                ("33", "game"),
                ("7", "music disk"),
                ("5", "diskmag"),
                ("6", "tool"),
                ("music", "music"),
                ("graphics", "graphics"),
            ]),
        }]
    }

    fn secret(&self) -> Option<SecretNeed> {
        Some(SecretNeed {
            name: "demozoo",
            what: "Demozoo API key",
            help_url: "https://demozoo.org/account/",
        })
    }

    fn search(&self, query: &Query, page: usize) -> Result<Page, String> {
        let list = self.list(query.field("type"))?;
        let words: Vec<String> =
            query.text.split_whitespace().map(|w| w.to_lowercase()).collect();
        let found: Vec<&Entry> = list
            .iter()
            .filter(|e| {
                let hay = format!("{} {}", e.title, e.authors).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect();
        let start = page.saturating_mul(PAGE_SIZE);
        let entries: Vec<Entry> =
            found.iter().skip(start).take(PAGE_SIZE).map(|e| (*e).clone()).collect();
        Ok(Page {
            entries,
            number: page,
            more: found.len() > start.saturating_add(PAGE_SIZE),
            total: Some(found.len()),
        })
    }

    fn sheet(&self, id: &str) -> Result<Sheet, String> {
        let id = id.trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("not a Demozoo production id: {id}"));
        }
        let key = self.key()?;
        parse_sheet(&self.get_json(&format!("{API}/productions/{id}/"), &key)?)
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

// ---- the answers of the API

/// A field that may be `null` or missing is its default.
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer).unwrap_or(None).unwrap_or_default())
}

#[derive(Deserialize, Default)]
struct Nick {
    #[serde(default, deserialize_with = "lenient")]
    name: String,
    #[serde(default, deserialize_with = "lenient")]
    abbreviation: String,
}

#[derive(Deserialize, Default)]
struct Named {
    #[serde(default, deserialize_with = "lenient")]
    name: String,
}

#[derive(Deserialize, Default)]
struct Kind {
    #[serde(default, deserialize_with = "lenient")]
    name: String,
}

#[derive(Deserialize, Default)]
struct Production {
    #[serde(default, deserialize_with = "lenient")]
    id: u64,
    #[serde(default, deserialize_with = "lenient")]
    title: String,
    #[serde(default, deserialize_with = "lenient")]
    author_nicks: Vec<Nick>,
    #[serde(default, deserialize_with = "lenient")]
    author_affiliation_nicks: Vec<Nick>,
    #[serde(default, deserialize_with = "lenient")]
    release_date: String,
    #[serde(default, deserialize_with = "lenient")]
    supertype: String,
    #[serde(default, deserialize_with = "lenient")]
    platforms: Vec<Named>,
    #[serde(default, deserialize_with = "lenient")]
    types: Vec<Kind>,
    #[serde(default, deserialize_with = "lenient")]
    tags: Vec<String>,
    #[serde(default, deserialize_with = "lenient")]
    credits: Vec<Credit>,
    #[serde(default, deserialize_with = "lenient")]
    download_links: Vec<DownloadLink>,
    #[serde(default, deserialize_with = "lenient")]
    release_parties: Vec<Party>,
    #[serde(default, deserialize_with = "lenient")]
    screenshots: Vec<Screenshot>,
}

#[derive(Deserialize, Default)]
struct Credit {
    #[serde(default, deserialize_with = "lenient")]
    nick: Nick,
    #[serde(default, deserialize_with = "lenient")]
    category: String,
    #[serde(default, deserialize_with = "lenient")]
    role: String,
}

#[derive(Deserialize, Default)]
struct DownloadLink {
    #[serde(default, deserialize_with = "lenient")]
    link_class: String,
    #[serde(default, deserialize_with = "lenient")]
    url: String,
}

#[derive(Deserialize, Default)]
struct Party {
    #[serde(default, deserialize_with = "lenient")]
    name: String,
}

#[derive(Deserialize, Default)]
struct Screenshot {
    #[serde(default, deserialize_with = "lenient")]
    original_url: String,
    #[serde(default, deserialize_with = "lenient")]
    standard_url: String,
    #[serde(default, deserialize_with = "lenient")]
    thumbnail_url: String,
}

#[derive(Deserialize, Default)]
struct Results {
    #[serde(default, deserialize_with = "lenient")]
    count: Option<usize>,
    #[serde(default, deserialize_with = "lenient")]
    next: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    results: Vec<Production>,
}

fn push_unique(list: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if !name.is_empty() && !list.iter().any(|n| n == name) {
        list.push(name.to_owned());
    }
}

fn authors_of(p: &Production) -> Vec<String> {
    let mut authors = Vec::new();
    for nick in p.author_nicks.iter().chain(&p.author_affiliation_nicks) {
        push_unique(&mut authors, &nick.name);
    }
    authors
}

fn kind_of(p: &Production) -> String {
    let mut kinds = Vec::new();
    for kind in &p.types {
        push_unique(&mut kinds, &kind.name);
    }
    if kinds.is_empty() {
        p.supertype.clone()
    } else {
        kinds.join(", ")
    }
}

fn entry_of(p: &Production) -> Entry {
    // "Nick (GRP)": the authors, then the group they release for
    let names = |nicks: &[Nick]| {
        let mut list = Vec::new();
        for n in nicks {
            push_unique(&mut list, &n.name);
        }
        list
    };
    let mut authors = names(&p.author_nicks).join(", ");
    let groups: Vec<String> = p
        .author_affiliation_nicks
        .iter()
        .map(|n| if n.abbreviation.is_empty() { n.name.clone() } else { n.abbreviation.clone() })
        .filter(|n| !n.is_empty())
        .collect();
    if !groups.is_empty() {
        if authors.is_empty() {
            authors = groups.join(", ");
        } else {
            authors = format!("{authors} ({})", groups.join(", "));
        }
    }
    Entry {
        id: p.id.to_string(),
        title: p.title.clone(),
        authors,
        kind: kind_of(p),
        date: p.release_date.clone(),
    }
}

/// The productions of one answer of `/productions/`, the address of the next, the total.
pub(crate) fn parse_results(body: &str) -> Result<(Vec<Entry>, Option<String>, Option<usize>), String> {
    let results: Results =
        serde_json::from_str(body).map_err(|e| format!("Demozoo: unexpected answer: {e}"))?;
    let entries = results.results.iter().filter(|p| p.id != 0).map(entry_of).collect();
    Ok((entries, results.next.filter(|n| !n.is_empty()), results.count))
}

/// One answer of `/productions/` as a page (the first, with the API's own paging).
#[cfg(test)]
pub(crate) fn parse_search(body: &str) -> Result<Page, String> {
    let (entries, next, total) = parse_results(body)?;
    Ok(Page { entries, number: 0, more: next.is_some(), total })
}

/// The answer of `/productions/{id}/` as a sheet.
pub(crate) fn parse_sheet(body: &str) -> Result<Sheet, String> {
    let p: Production =
        serde_json::from_str(body).map_err(|e| format!("Demozoo: unexpected answer: {e}"))?;
    if p.id == 0 {
        return Err("Demozoo: no such production".to_owned());
    }
    let mut platforms = Vec::new();
    for platform in &p.platforms {
        push_unique(&mut platforms, &platform.name);
    }
    let screenshot = p.screenshots.iter().find_map(|s| {
        [&s.standard_url, &s.original_url, &s.thumbnail_url]
            .into_iter()
            .find(|u| !u.is_empty())
            .cloned()
    });
    Ok(Sheet {
        title: p.title.clone(),
        authors: authors_of(&p),
        date: p.release_date.clone(),
        kind: kind_of(&p),
        platforms,
        description: description_of(&p),
        screenshot,
        // the other screenshots, in the API's order
        more_screenshots: p
            .screenshots
            .iter()
            .filter_map(|s| [&s.standard_url, &s.original_url, &s.thumbnail_url].into_iter().find(|u| !u.is_empty()).cloned())
            .skip(1)
            .collect(),
        page_url: Some(format!("https://demozoo.org/productions/{}/", p.id)),
        links: links_of(&p),
    })
}

/// The API has no notes: the credits, the party and the tags stand for them.
fn description_of(p: &Production) -> String {
    let mut lines = Vec::new();
    let mut categories: Vec<(String, Vec<String>)> = Vec::new();
    for credit in &p.credits {
        let category = if credit.category.is_empty() { "Credits" } else { credit.category.as_str() };
        let name = if credit.role.is_empty() {
            credit.nick.name.clone()
        } else {
            format!("{} ({})", credit.nick.name, credit.role)
        };
        match categories.iter_mut().find(|(c, _)| c == category) {
            Some((_, names)) => push_unique(names, &name),
            None => categories.push((category.to_owned(), vec![name])),
        }
    }
    for (category, names) in categories {
        lines.push(format!("{category}: {}", names.join(", ")));
    }
    let parties: Vec<&str> =
        p.release_parties.iter().map(|x| x.name.as_str()).filter(|n| !n.is_empty()).collect();
    if !parties.is_empty() {
        lines.push(format!("Released at: {}", parties.join(", ")));
    }
    if !p.tags.is_empty() {
        lines.push(format!("Tags: {}", p.tags.join(", ")));
    }
    lines.join("\n")
}

/// How early a link is offered: a file itself, then scene.org, archives, the other catalogues
/// (a page to cross), anything else.
fn link_rank(url: &str) -> u8 {
    let Ok(parsed) = url::Url::parse(url) else { return 5 };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    // `domain` itself or one of its subdomains
    let on = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if FILE_EXTENSIONS.iter().any(|ext| path.ends_with(&format!(".{ext}"))) {
        if on("scene.org") || on("demozoo.org") { 1 } else { 0 }
    } else if on("scene.org") {
        2
    } else if on("archive.org") {
        3
    } else if on("cpc-power.com") || on("cpcrulez.fr") {
        4
    } else {
        5
    }
}

fn links_of(p: &Production) -> Vec<Link> {
    let mut links: Vec<Link> = Vec::new();
    for link in &p.download_links {
        let url = link.url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://"))
            || links.iter().any(|l| l.url == url)
        {
            continue;
        }
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_owned()))
            .unwrap_or_default();
        let label = match link.link_class.as_str() {
            "SceneOrgFile" => "scene.org".to_owned(),
            _ if host.is_empty() => link.link_class.clone(),
            _ => host,
        };
        links.push(Link { label, url: url.to_owned() });
    }
    links.sort_by_key(|l| link_rank(&l.url)); // stable
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/demozoo/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    #[test]
    fn a_search_page() {
        let page = parse_search(&fixture("search_demos.json")).unwrap();
        assert_eq!(page.entries.len(), 3);
        assert!(page.more);
        assert_eq!(page.total, Some(369));
        let first = &page.entries[0];
        assert_eq!(first.id, "392469");
        assert_eq!(first.title, "2nd Demo");
        assert_eq!(first.kind, "Demo");
        assert!(!first.authors.is_empty());
    }

    #[test]
    fn a_sheet_with_a_group_a_date_and_a_file() {
        let sheet = parse_sheet(&fixture("production_306589.json")).unwrap();
        assert_eq!(sheet.title, "1Kraftwerk");
        assert_eq!(sheet.authors, ["PulkoMandy", "Shinra"]);
        assert_eq!(sheet.date, "2022-03-19");
        assert_eq!(sheet.kind, "1K Intro");
        assert_eq!(sheet.platforms, ["Amstrad CPC"]);
        assert!(sheet.description.contains("source-available"));
        assert_eq!(
            sheet.screenshot.as_deref(),
            Some("https://media.demozoo.org/screens/s/29/23/25ca.309936.png")
        );
        assert_eq!(sheet.links.len(), 1);
        assert!(sheet.links[0].url.ends_with("1KRAFT.zip"));
    }

    #[test]
    fn links_come_files_first_and_a_missing_date_is_empty() {
        let sheet = parse_sheet(&fixture("production_119618.json")).unwrap();
        assert_eq!(sheet.date, "");
        let urls: Vec<&str> = sheet.links.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(urls[0], "https://files.scene.org/view/demos/groups/new_generation_crew/3d_demo_preview.zip");
        assert_eq!(sheet.links[0].label, "scene.org");
        assert_eq!(sheet.links[1].label, "cpcrulez.fr");
        assert!(sheet.description.contains("Code: Zaltor, Xulax, Cubix"));
        assert!(sheet.description.contains("Graphics: Zaltor, Xulax"));
    }

    #[test]
    fn a_party_is_in_the_description() {
        let sheet = parse_sheet(&fixture("production_169722.json")).unwrap();
        assert!(sheet.description.contains("Released at: Croco Chanel 1999"));
    }

    #[test]
    fn bad_or_poor_answers_do_not_panic() {
        assert!(parse_search("not json").is_err());
        assert!(parse_sheet("{\"detail\":\"Invalid token.\"}").is_err());
        let page = parse_search("{\"count\":null,\"results\":[{\"id\":1,\"title\":null,\"types\":null}]}")
            .unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].title, "");
        assert!(!page.more);
        assert!(parse_sheet("{\"id\":5}").is_ok());
    }

    #[test]
    fn type_filters() {
        assert_eq!(type_filter(""), "");
        assert_eq!(type_filter("music"), "&supertype=music");
        assert_eq!(type_filter("33"), "&production_type=33");
        assert_eq!(type_filter("1&x=2"), "");
    }

    #[test]
    fn newest_first() {
        let e = |t: &str, d: &str| Entry { title: t.into(), date: d.into(), ..Entry::default() };
        let mut v = vec![e("a", ""), e("b", "2009"), e("c", "2022-03-19"), e("d", "2009-05")];
        sort_newest_first(&mut v);
        let order: Vec<&str> = v.iter().map(|x| x.title.as_str()).collect();
        assert_eq!(order, ["c", "d", "b", "a"]);
    }

    /// `cargo test -- --ignored demozoo_live`, with `DEMOZOO_API_KEY` or a saved key.
    #[test]
    #[ignore]
    fn demozoo_live() {
        if secrets::get("demozoo").is_none() {
            eprintln!("no Demozoo key: skipped");
            return;
        }
        let api = DemozooApi::new(Client::new());
        let mut query = Query::default();
        query.text = "batman".to_owned();
        let page = api.search(&query, 0).unwrap();
        eprintln!("{} results", page.total.unwrap_or(0));
        let Some(entry) = page.entries.first() else { panic!("no result for batman") };
        let sheet = api.sheet(&entry.id).unwrap();
        eprintln!("{} / {:?} / {} links", sheet.title, sheet.authors, sheet.links.len());
        assert!(!sheet.title.is_empty());
        if let Some(shot) = &sheet.screenshot {
            assert!(!api.image(shot).unwrap().is_empty());
        }
    }
}

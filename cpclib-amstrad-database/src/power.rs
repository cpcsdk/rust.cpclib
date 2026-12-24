//! CPC Power (<https://www.cpc-power.com>) as a [`Catalogue`].
//!
//! What the site does, as found with a plain HTTP client:
//! - the list is `index.php?page=database&lemot=<text>&r1=1&r2=1&r3=1&position=<n>`: `position` is
//!   the number of the page (from 1, twenty productions a page), `<em>N fiches</em>` is the total,
//!   the links of the navigation bar (`.BarreNav`) carry the last `position`;
//! - the sheet of a production is `index.php?page=detail&num=<id>`, its files are on the tab
//!   `index.php?page=detail&onglet=dumps&num=<id>`: each file has a button whose `onClick` is
//!   `popup_download_part(<fiche>,<slot>,<rang>)`, a window on
//!   `extraZipDownloadPart.php?fiche=..&slot=..&rang=..`;
//! - that address answers with a captcha made for a human (two images, `captchaImgCode.php` with
//!   three letters and `captchaImgOrdre.php` with the order to write them in) and a form
//!   (`POST extraZipDownloadPart.php?test=1`, the field `visualkey`). The session (a `PHPSESSID`
//!   cookie, kept by the shared [`Client`]) is what remembers which file is asked for. A wrong
//!   answer shows the captcha again.

use std::io::Cursor;
use std::sync::Arc;

use scraper::{ElementRef, Html, Node, Selector};
use serde::{Deserialize, Serialize};

use crate::catalogue::{Captcha, Catalogue, Entry, Field, FieldKind, Link, Page, Query, Resolved, Sheet};
use crate::net::{Client, Response};

const BASE: &str = "https://www.cpc-power.com/";

/// How many productions the site lists on a page.
const PAGE_SIZE: usize = 20;

pub struct CpcPower {
    client: Arc<Client>,
}

impl CpcPower {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client }
    }
}

impl Catalogue for CpcPower {
    fn name(&self) -> &'static str {
        "CPC Power"
    }

    fn fields(&self) -> Vec<Field> {
        vec![Field { key: "year", label: "Year", kind: FieldKind::Text }]
    }

    fn search(&self, query: &Query, page: usize) -> Result<Page, String> {
        let url = search_url(query, page)?;
        let response = self.client.get(&url)?;
        let base = url::Url::parse(&response.url).map_err(|e| e.to_string())?;
        let parsed = parse_list(&response.text(), &base);
        let more = match parsed.last {
            Some(last) => page + 1 < last,
            None => parsed.entries.len() >= PAGE_SIZE,
        };
        // a page after the last one shows another page: not its productions
        let beyond = parsed.last.is_some_and(|last| page + 1 > last);
        Ok(Page {
            entries: if beyond { Vec::new() } else { parsed.entries },
            number: page,
            more: more && !beyond,
            total: parsed.total,
        })
    }

    fn sheet(&self, id: &str) -> Result<Sheet, String> {
        let id = id.trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("CPC Power: bad production number {id:?}"));
        }
        let url = format!("{BASE}index.php?page=detail&num={id}");
        let response = self.client.get(&url)?;
        let base = url::Url::parse(&response.url).map_err(|e| e.to_string())?;
        let mut sheet = parse_sheet(&response.text(), &base);
        sheet.page_url = Some(url.clone());
        if sheet.title.is_empty() {
            return Err(format!("CPC Power: no sheet for the production {id}"));
        }
        // the files are on another tab; a failure there is not a failure of the sheet
        match self.client.get(&dumps_url(id)) {
            Ok(dumps) => {
                if let Ok(base) = url::Url::parse(&dumps.url) {
                    sheet.links = parse_dumps(&dumps.text(), &base);
                }
            }
            // told, not hidden behind "no download known"
            Err(error) => {
                if !sheet.description.is_empty() {
                    sheet.description.push_str("\n\n");
                }
                sheet.description.push_str(&format!("(the downloads could not be read: {error})"));
            }
        }
        Ok(sheet)
    }

    fn resolve(&self, link: &Link) -> Result<Resolved, String> {
        // a file downloaded before is not asked again (nor its captcha)
        if let Some(hit) = crate::follow::cached_file(&link.url) {
            return Ok(hit);
        }
        let resolved = download(&self.client, &link.url, &link.url)?;
        crate::follow::remember(&link.url, &resolved);
        Ok(resolved)
    }

    fn answer(&self, captcha: &Captcha, answer: &str) -> Result<Resolved, String> {
        let state: CaptchaState =
            serde_json::from_str(&captcha.state).map_err(|e| format!("CPC Power: bad captcha state: {e}"))?;
        let mut fields: Vec<(&str, &str)> = state.hidden.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        fields.push((state.field.as_str(), answer.trim()));
        let headers = [("Referer", state.referer.as_str())];
        // the state comes from the window: it only sends to the site
        check_address(&state.form)?;
        let response = self.client.post_form(&state.form, &fields, &headers)?;
        let resolved = handle(&self.client, &response, &state.link, 0)?;
        // the file a captcha was answered for is kept under the link that asked for it
        if !state.link.is_empty() {
            crate::follow::remember(&state.link, &resolved);
        }
        Ok(resolved)
    }

    fn image(&self, url: &str) -> Result<Vec<u8>, String> {
        crate::cache::image(&self.client, url)
    }
}

/// `url` is an address the state may send to: only cpc-power.com.
fn check_address(url: &str) -> Result<(), String> {
    match url::Url::parse(url) {
        Ok(u) if is_power(&u) => Ok(()),
        _ => Err(format!("CPC Power: {url} is not a CPC Power address")),
    }
}

/// A page of cpc-power.com that stands in front of a file (the catalogue's own), followed as the
/// catalogue does: `None` for any other address.
pub fn page(client: &Client, url: &str) -> Result<Option<Resolved>, String> {
    let Ok(parsed) = url::Url::parse(url) else { return Ok(None) };
    if !is_power(&parsed) {
        return Ok(None);
    }
    let path = parsed.path().to_ascii_lowercase();
    if path.ends_with("/extrazipdownloadpart.php") || path.ends_with("/extrazipdownload.php") {
        return download(client, url, url).map(Some);
    }
    if path.ends_with("/index.php") || path == "/" || path.is_empty() {
        let get = |key: &str| parsed.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
        if get("page").as_deref() == Some("detail") && matches!(get("onglet").as_deref(), None | Some("dumps") | Some("infos")) {
            let Some(id) = get("num").filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) else {
                return Ok(None);
            };
            let dumps = client.get(&dumps_url(&id))?;
            let base = url::Url::parse(&dumps.url).map_err(|e| e.to_string())?;
            return match parse_dumps(&dumps.text(), &base).into_iter().next() {
                Some(link) => download(client, &link.url, &link.url).map(Some),
                None => Ok(Some(Resolved::Page { url: url.to_owned() })),
            };
        }
    }
    Ok(None)
}

fn is_power(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|h| {
            let h = h.to_ascii_lowercase();
            h == "cpc-power.com" || h.ends_with(".cpc-power.com")
        })
}

fn dumps_url(id: &str) -> String {
    format!("{BASE}index.php?page=detail&onglet=dumps&num={id}")
}

/// Starts the download of `url` (a window of the site): the file, or the captcha.
fn download(client: &Client, url: &str, link: &str) -> Result<Resolved, String> {
    let referer = url::Url::parse(url)
        .ok()
        .and_then(|u| u.query_pairs().find(|(k, _)| k == "fiche").map(|(_, v)| v.into_owned()))
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .map(|id| dumps_url(&id));
    let headers: Vec<(&str, &str)> = referer.iter().map(|r| ("Referer", r.as_str())).collect();
    let response = client.get_with(url, &headers, None)?;
    handle(client, &response, link, 0)
}

/// What the site answers to a download or to an answer.
fn handle(client: &Client, response: &Response, link: &str, depth: u8) -> Result<Resolved, String> {
    if !response.is_web_page() {
        return Ok(crate::follow::file_of(response));
    }
    let html = response.text();
    let base = url::Url::parse(&response.url).map_err(|e| e.to_string())?;
    if let Some(form) = parse_captcha(&html, &base) {
        return fetch_captcha(client, form, &response.url, link);
    }
    // a page that leads to the file
    if let Some(link) = crate::follow::file_link(response) {
        let next = client.get(&link)?;
        if !next.is_web_page() {
            return Ok(crate::follow::file_of(&next));
        }
    }
    // a browser is sent on to the download after a while (the page that answers a captcha)
    if depth < 3 {
        if let Some((delay, target)) = crate::follow::delayed_redirect(&html, &base) {
            std::thread::sleep(delay);
            let next = client.get_with(target.as_str(), &[("Referer", response.url.as_str())], None)?;
            return handle(client, &next, link, depth + 1);
        }
    }
    // the page waits and starts the download in a way not read above: the first address in it that
    // looks like the file
    if depth < 3 {
        if let Some((delay, target)) = crate::follow::loose_target(&html, &base) {
            std::thread::sleep(delay);
            let next = client.get_with(target.as_str(), &[("Referer", response.url.as_str())], None)?;
            if next.url != response.url {
                return handle(client, &next, link, depth + 1);
            }
        }
    }
    if html.trim().is_empty() {
        return Err("CPC Power: the site answered nothing (a download needs the page of the production first)".into());
    }
    // what nothing here could read is kept to be looked at
    let note = crate::cache::save_note("last-power-answer.html", &response.body);
    // a phone cannot show the file: the start of what the page says goes in the message
    let excerpt: String = html.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(600).collect();
    Err(match note {
        Some(path) => format!(
            "CPC Power: the site answered a page that is neither a file nor a captcha; it is saved in {} (please send it). It starts with: {excerpt}",
            path.display()
        ),
        None => format!("CPC Power: the site answered a page that is neither a file nor a captcha. It starts with: {excerpt}"),
    })
}

/// The captcha form of a page: where it goes, with what.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CaptchaForm {
    action: url::Url,
    field: String,
    hidden: Vec<(String, String)>,
    images: Vec<url::Url>,
}

/// What `answer` needs; no cookie (the client keeps them).
#[derive(Serialize, Deserialize)]
struct CaptchaState {
    form: String,
    field: String,
    hidden: Vec<(String, String)>,
    referer: String,
    /// The link whose download asked the captcha: what the file is cached under.
    #[serde(default)]
    link: String,
}

fn fetch_captcha(client: &Client, form: CaptchaForm, page_url: &str, link: &str) -> Result<Resolved, String> {
    let mut images = Vec::new();
    for image in &form.images {
        images.push(client.get_with(image.as_str(), &[("Referer", page_url)], None)?.body);
    }
    let state = CaptchaState {
        form: form.action.to_string(),
        field: form.field,
        hidden: form.hidden,
        referer: page_url.to_owned(),
        link: link.to_owned(),
    };
    let state = serde_json::to_string(&state).map_err(|e| e.to_string())?;
    Ok(Resolved::Captcha(Captcha { image: stack_pngs(&images), state }))
}

/// The page asks for a captcha: its form (a text field and pictures), `None` for any other page.
fn parse_captcha(html: &str, base: &url::Url) -> Option<CaptchaForm> {
    let doc = Html::parse_document(html);
    let forms = Selector::parse("form").ok()?;
    let texts = Selector::parse("input").ok()?;
    let imgs = Selector::parse("img[src]").ok()?;
    let has_field = |f: &scraper::ElementRef| {
        f.select(&texts).any(|i| {
            let kind = i.value().attr("type").unwrap_or("text");
            kind.eq_ignore_ascii_case("text") && i.value().attr("name").is_some()
        })
    };
    let is_captcha = |src: &str| src.to_ascii_lowercase().contains("captcha");
    // the form that holds the pictures (a search form may come first); else the first with a field
    let form = doc
        .select(&forms)
        .find(|f| has_field(f) && f.select(&imgs).any(|i| i.value().attr("src").is_some_and(is_captcha)))
        .or_else(|| doc.select(&forms).find(has_field))?;
    let field = form
        .select(&texts)
        .filter(|i| i.value().attr("type").unwrap_or("text").eq_ignore_ascii_case("text"))
        .find_map(|i| i.value().attr("name"))?
        .to_owned();
    let hidden = form
        .select(&texts)
        .filter(|i| i.value().attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")))
        .filter_map(|i| Some((i.value().attr("name")?.to_owned(), i.value().attr("value").unwrap_or("").to_owned())))
        .collect();
    let action = base.join(form.value().attr("action").unwrap_or("")).ok()?;
    // the pictures of the captcha (a page of the site with a search form is not one)
    let pictures = |scope: &mut dyn Iterator<Item = scraper::ElementRef>| -> Vec<url::Url> {
        scope
            .filter_map(|i| base.join(i.value().attr("src")?).ok())
            .filter(|u| u.path().to_ascii_lowercase().contains("captcha"))
            .collect()
    };
    // the pictures may be outside the form's tags: the whole page's
    let images = pictures(&mut doc.select(&imgs));
    if images.is_empty() {
        return None;
    }
    Some(CaptchaForm { action, field, hidden, images })
}

/// The images one under the other as a single PNG (the site's captcha is two pictures to read
/// together); a single picture, or pictures that do not fit together, give the first.
fn stack_pngs(images: &[Vec<u8>]) -> Vec<u8> {
    let first = images.first().cloned().unwrap_or_default();
    if images.len() < 2 {
        return first;
    }
    stack_pngs_checked(images).unwrap_or(first)
}

fn stack_pngs_checked(images: &[Vec<u8>]) -> Option<Vec<u8>> {
    // each picture as RGBA, 8 bits (the two may not be of the same kind or width)
    let mut decoded: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    for bytes in images {
        let mut decoder = png::Decoder::new(Cursor::new(bytes.as_slice()));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let mut buffer = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buffer).ok()?;
        let data = buffer.get(..info.buffer_size())?;
        let rgba: Vec<u8> = match info.color_type {
            png::ColorType::Rgba => data.to_vec(),
            png::ColorType::Rgb => data.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::GrayscaleAlpha => data.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return None,
        };
        decoded.push((info.width, info.height, rgba));
    }
    let width = decoded.iter().map(|(w, _, _)| *w).max()?;
    let height: u32 = decoded.iter().map(|(_, h, _)| *h).sum();
    // white where a narrower picture does not reach
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for (w, _, rgba) in &decoded {
        for row in rgba.chunks_exact(*w as usize * 4) {
            pixels.extend_from_slice(row);
            pixels.extend(std::iter::repeat(255u8).take((width - w) as usize * 4));
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&pixels).ok()?;
    }
    Some(out)
}

fn search_url(query: &Query, page: usize) -> Result<String, String> {
    let mut url = url::Url::parse(BASE).map_err(|e| e.to_string())?;
    url = url.join("index.php").map_err(|e| e.to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("page", "database");
        let text = query.text.trim();
        if !text.is_empty() {
            // the site's own defaults: the title, the keywords, the details of the sheet
            pairs.append_pair("lemot", text).append_pair("r1", "1").append_pair("r2", "1").append_pair("r3", "1");
        }
        let year = query.field("year").trim();
        if !year.is_empty() {
            pairs.append_pair("year", year);
        }
        pairs.append_pair("position", &(page + 1).to_string());
    }
    Ok(url.to_string())
}

/// What a list page holds.
#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedList {
    entries: Vec<Entry>,
    /// "N fiches".
    total: Option<usize>,
    /// The number of the last page (from 1) the navigation bar leads to.
    last: Option<usize>,
}

fn selector(css: &str) -> Selector {
    // the selectors are literals of this file
    Selector::parse(css).unwrap_or_else(|_| Selector::parse("never-matches-anything").expect("valid selector"))
}

fn text_of(element: ElementRef<'_>) -> String {
    clean(&element.text().collect::<String>())
}

/// The name of a sheet in a list, its other names between brackets: a line each
/// on the page.
fn title_of(link: ElementRef<'_>) -> String {
    let mut names = vec![String::new()];
    for node in link.descendants() {
        match node.value() {
            Node::Text(text) => names.last_mut().unwrap().push_str(text),
            Node::Element(element) if element.name() == "br" => names.push(String::new()),
            _ => {}
        }
    }
    let mut names = names.iter().map(|name| clean(name)).filter(|name| !name.is_empty());
    let title = names.next().unwrap_or_default();
    let others = names.collect::<Vec<_>>().join(", ");
    if others.is_empty() { title } else { format!("{title} ({others})") }
}

fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_list(html: &str, base: &url::Url) -> ParsedList {
    let doc = Html::parse_document(html);
    let mut list = ParsedList::default();
    let (cart, link, cat, head) = (
        selector(".listingcart"),
        selector(".listingcarttitre a[href]"),
        selector(".listingcartcat a"),
        selector("h2.listebdd"),
    );
    for item in doc.select(&cart) {
        let Some(a) = item.select(&link).next() else { continue };
        let Some(id) = a
            .value()
            .attr("href")
            .and_then(|href| base.join(href).ok())
            .and_then(|u| u.query_pairs().find(|(k, _)| k == "num").map(|(_, v)| v.into_owned()))
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let title = title_of(a);
        if title.is_empty() {
            continue;
        }
        let (date, authors) = match item.select(&head).next().map(text_of) {
            Some(line) => match line.split_once('\u{a9}') {
                Some((year, who)) => (year.trim().to_owned(), who.trim().to_owned()),
                None => (line, String::new()),
            },
            None => (String::new(), String::new()),
        };
        let kind = item
            .select(&cat)
            .next()
            .and_then(|a| a.value().attr("title"))
            .map(|t| clean(t.trim_end_matches('"')))
            .unwrap_or_default();
        list.entries.push(Entry { id, title, authors, kind, date });
    }
    list.total = doc.select(&selector("div.centrer em")).find_map(|em| {
        let text = text_of(em);
        // "20 212 fiches": the digits before the word, whatever separates the thousands
        let (number, rest) = text.split_once("fiche")?;
        rest.chars().all(|c| c.is_alphabetic() || c.is_whitespace() || c == '.')
            .then(|| number.chars().filter(char::is_ascii_digit).collect::<String>().parse().ok())
            .flatten()
    });
    list.last = doc
        .select(&selector(".BarreNav a[href]"))
        .filter_map(|a| {
            let href = a.value().attr("href")?;
            base.join(href).ok()?.query_pairs().find(|(k, _)| k == "position")?.1.parse::<usize>().ok()
        })
        .max();
    list
}

/// The sheet of a production (without its links: they are on another tab).
fn parse_sheet(html: &str, base: &url::Url) -> Sheet {
    let doc = Html::parse_document(html);
    let mut sheet = Sheet::default();

    // the title is the banner "alias" of the sheet, one line a name: the first is the title
    if let Some(alias) = doc.select(&selector("#cartouche_alias")).next() {
        let mut names = lines_of(alias).into_iter();
        sheet.title = names.next().unwrap_or_default();
        let other: Vec<String> = names.collect();
        if !other.is_empty() {
            sheet.description = format!("Also known as: {}", other.join(" / "));
        }
    }

    let mut authors: Vec<String> = Vec::new();
    if let Some(head) = doc.select(&selector("#cartouche_titre")).next() {
        // "(c) Company (<year>)": the text of the banner itself, not of its children
        let own: String = head
            .children()
            .filter_map(|n| match n.value() {
                Node::Text(t) => Some(t.to_string()),
                _ => None,
            })
            .collect();
        let company = clean(&own);
        let company = company.trim_start_matches('\u{a9}').trim().trim_end_matches(')').trim_end_matches('(').trim();
        if !company.is_empty() {
            authors.push(company.to_owned());
        }
        if let Some(year) = head.select(&selector("a[href*='year=']")).next() {
            sheet.date = text_of(year);
        }
    }
    sheet.kind = doc
        .select(&selector("#cartouche_categorie a"))
        .next()
        .and_then(|a| a.value().attr("title"))
        .map(|t| clean(t.trim_end_matches('"')))
        .unwrap_or_default();
    for img in doc.select(&selector(".cartouche_logo_machine img")) {
        if let Some(model) = img.value().attr("alt").map(clean).filter(|m| !m.is_empty()) {
            if !sheet.platforms.contains(&model) {
                sheet.platforms.push(model);
            }
        }
    }
    sheet.screenshot = doc
        .select(&selector("img#pictcpcold"))
        .next()
        .and_then(|img| img.value().attr("src"))
        .and_then(|src| base.join(src).ok())
        .map(|u| u.to_string());

    // the sections: `<div class=soustitre>- NAME -</div><div class=paragraphe>...`
    let mut about: Vec<String> = Vec::new();
    for title in doc.select(&selector("div.soustitre")) {
        let name = text_of(title).trim_matches(|c: char| c == '-' || c.is_whitespace()).to_uppercase();
        let Some(body) = title
            .next_siblings()
            .filter_map(ElementRef::wrap)
            .next()
            .filter(|e| e.value().has_class("paragraphe", scraper::CaseSensitivity::CaseSensitive))
        else {
            continue;
        };
        match name.as_str() {
            "STAFF" => {
                for a in body.select(&selector("a[href*='lemot=']")) {
                    let who = text_of(a);
                    if !who.is_empty() && !authors.contains(&who) {
                        authors.push(who);
                    }
                }
            }
            "DESCRIPTION" | "DIVERS" => {
                let text = lines_of(body).join("\n");
                if !text.is_empty() {
                    about.push(text);
                }
            }
            _ => {}
        }
    }
    if !about.is_empty() {
        if !sheet.description.is_empty() {
            sheet.description.push_str("\n\n");
        }
        sheet.description.push_str(&about.join("\n\n"));
    }
    sheet.authors = authors;
    sheet
}

/// The text of an element, one entry per line (`<br>` ends one), blank lines dropped.
fn lines_of(element: ElementRef<'_>) -> Vec<String> {
    let mut lines = vec![String::new()];
    for node in element.descendants() {
        match node.value() {
            Node::Text(t) => {
                if let Some(last) = lines.last_mut() {
                    last.push_str(t);
                }
            }
            Node::Element(e) if e.name() == "br" => lines.push(String::new()),
            _ => {}
        }
    }
    lines.iter().map(|l| clean(l)).filter(|l| !l.is_empty()).collect()
}

/// The files of the "dumps" tab: one link a file, labelled with its name.
fn parse_dumps(html: &str, base: &url::Url) -> Vec<Link> {
    let doc = Html::parse_document(html);
    let mut links: Vec<Link> = Vec::new();
    for a in doc.select(&selector("a[onclick]")) {
        let Some(onclick) = a.value().attr("onclick") else { continue };
        let (page, numbers) = if let Some(args) = call_args(onclick, "popup_download_part") {
            ("extraZipDownloadPart.php", args)
        } else if let Some(args) = call_args(onclick, "popup_download_zip") {
            ("extraZipDownload.php", args)
        } else {
            continue;
        };
        let part = page.ends_with("Part.php");
        let wanted = if part { 3 } else { 2 };
        if numbers.len() != wanted {
            continue;
        }
        let Ok(mut url) = base.join(page) else { continue };
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("fiche", &numbers[0].to_string()).append_pair("slot", &numbers[1].to_string());
            if part {
                pairs.append_pair("rang", &numbers[2].to_string());
            }
        }
        // the name is the text of the cell, after the button
        let label = a
            .parent()
            .and_then(ElementRef::wrap)
            .and_then(|cell| {
                cell.children().find_map(|n| match n.value() {
                    Node::Text(t) if !clean(t).is_empty() => Some(clean(t)),
                    _ => None,
                })
            })
            .unwrap_or_else(|| "download".to_owned());
        let url = url.to_string();
        if !links.iter().any(|l| l.url == url) {
            links.push(Link { label, url });
        }
    }
    links
}

/// The numbers `name(1,2,3)` is called with in a piece of JavaScript.
fn call_args(script: &str, name: &str) -> Option<Vec<u64>> {
    let rest = script.split_once(&format!("{name}("))?.1;
    let inside = rest.split_once(')')?.0;
    inside.split(',').map(|n| n.trim().parse::<u64>().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/power").join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn base(path: &str) -> url::Url {
        url::Url::parse(&format!("{BASE}{path}")).expect("a valid address")
    }

    #[test]
    fn the_first_page_of_the_base() {
        let list = parse_list(&fixture("list_all_p1.html"), &base("index.php?page=database"));
        assert_eq!(list.total, Some(20212));
        assert_eq!(list.last, Some(1011));
        assert_eq!(list.entries.len(), 3);
        let first = &list.entries[0];
        assert_eq!(first.id, "11877");
        assert_eq!(first.title, "Alternate Winter Games");
        assert_eq!(first.authors, "_PROTOTYPE_");
        assert_eq!(first.date, "1989");
        assert_eq!(first.kind, "DEMO -> Graphisme");
    }

    #[test]
    fn the_other_names_of_a_title() {
        let html = r#"<div class="listingcart"><div class="listingcarttitre"><a href="index.php?page=detail&amp;num=1989"> <font class="surligne">Sorcery</font>+<br /><span><font class="surligne">Sorcery</font> Plus<br /></span></a></div></div>"#;
        let list = parse_list(html, &base("index.php?page=database"));
        assert_eq!(list.entries[0].title, "Sorcery+ (Sorcery Plus)");
    }

    #[test]
    fn the_last_page_of_a_search() {
        let list = parse_list(&fixture("list_sorcery_p2.html"), &base("index.php?page=database"));
        assert_eq!(list.total, Some(28));
        assert_eq!(list.last, Some(2));
        assert_eq!(list.entries.len(), 8);
        assert_eq!(list.entries[0].id, "10680");
        // the highlighted word does not split the title
        assert_eq!(list.entries[0].title, "Swords & Sorcery II Heroquest");
        assert_eq!(list.entries[0].date, "1986");
    }

    #[test]
    fn a_search_keeps_its_text_year_and_page() {
        let mut query = Query { text: "Swords & Sorcery".into(), ..Query::default() };
        query.fields.insert("year".into(), "1986".into());
        let url = url::Url::parse(&search_url(&query, 1).unwrap()).unwrap();
        let pairs: Vec<(String, String)> = url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        assert!(pairs.contains(&("page".into(), "database".into())));
        assert!(pairs.contains(&("lemot".into(), "Swords & Sorcery".into())));
        assert!(pairs.contains(&("year".into(), "1986".into())));
        // from 0 here, from 1 for the site
        assert!(pairs.contains(&("position".into(), "2".into())));
        let nothing = url::Url::parse(&search_url(&Query::default(), 0).unwrap()).unwrap();
        assert!(!nothing.query().unwrap_or("").contains("lemot"));
        assert!(nothing.query().unwrap_or("").contains("position=1"));
    }

    #[test]
    fn the_sheet_of_a_compilation() {
        let sheet = parse_sheet(&fixture("sheet_6_super_arcades.html"), &base("index.php?page=detail&num=7383"));
        // not the banner of the site
        assert_eq!(sheet.title, "6 Super Arcades");
        assert!(sheet.description.contains("Also known as: Six Super Arcades"));
        assert!(sheet.description.contains("Comprend 6 jeux"));
        assert_eq!(sheet.date, "1988");
        assert_eq!(sheet.kind, "COMPILATION -> Officielle");
        assert_eq!(sheet.platforms, vec!["cpc".to_owned()]);
        assert_eq!(sheet.authors[0], "Ocean Software");
        assert!(sheet.authors.contains(&"Continent".to_owned()));
        assert_eq!(
            sheet.screenshot.as_deref(),
            Some("https://www.cpc-power.com/extra_lire_fichier.php?extra=cpcold&fiche=7383&slot=1&part=A&type=.png")
        );
    }

    #[test]
    fn the_sheet_of_a_demo_has_its_authors() {
        let sheet = parse_sheet(&fixture("sheet_demo.html"), &base("index.php?page=detail&num=11877"));
        assert_eq!(sheet.title, "Alternate Winter Games");
        assert_eq!(sheet.authors, vec!["_PROTOTYPE_".to_owned(), "Georg ODENTHAL".to_owned(), "Odiesoft".to_owned()]);
        assert_eq!(sheet.kind, "DEMO -> Graphisme");
    }

    #[test]
    fn the_files_of_the_dumps_tab() {
        let links = parse_dumps(&fixture("dumps_6_super_arcades.html"), &base("index.php?page=detail&onglet=dumps&num=7383"));
        assert_eq!(links.len(), 4);
        assert_eq!(
            links[0].url,
            "https://www.cpc-power.com/extraZipDownloadPart.php?fiche=7383&slot=10&rang=0"
        );
        assert!(links[0].label.ends_with("(Face 1A) (1988) (CPM) [Original] [COMPILATION] (Weak Sectors).dsk"));
        assert!(links[3].url.ends_with("rang=3"));
        // nothing guessed from other links
        let none = parse_dumps("<a href='x.zip'>download</a>", &base("index.php"));
        assert!(none.is_empty());
    }

    #[test]
    fn the_captcha_form() {
        let page_url = base("extraZipDownloadPart.php?fiche=11877&slot=1&rang=0");
        let form = parse_captcha(&fixture("captcha.html"), &page_url).expect("a captcha");
        assert_eq!(form.action.as_str(), "https://www.cpc-power.com/extraZipDownloadPart.php?test=1");
        assert_eq!(form.field, "visualkey");
        assert!(form.hidden.is_empty());
        let images: Vec<&str> = form.images.iter().map(|u| u.as_str()).collect();
        assert_eq!(
            images,
            ["https://www.cpc-power.com/captchaImgCode.php", "https://www.cpc-power.com/captchaImgOrdre.php"]
        );
        // a page of the site that is not a captcha
        assert!(parse_captcha(&fixture("sheet_demo.html"), &page_url).is_none());
    }

    #[test]
    fn two_pictures_make_one() {
        let one = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/power/captcha_letters.png")).unwrap();
        let two = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/power/captcha_order.png")).unwrap();
        let both = stack_pngs(&[one.clone(), two]);
        let reader = png::Decoder::new(Cursor::new(both.as_slice())).read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (200, 100));
        // not decodable: the first as it is
        assert_eq!(stack_pngs(&[one.clone(), b"nope".to_vec()]), one);
    }

    #[test]
    fn only_cpc_power_pages_are_ours() {
        let client = Client::new();
        assert!(page(&client, "https://example.org/index.php?page=detail&num=1").unwrap().is_none());
        assert!(page(&client, "not a url").unwrap().is_none());
        assert!(page(&client, "https://www.cpc-power.com.evil.org/index.php?page=detail&num=1").unwrap().is_none());
    }

    #[test]
    fn the_state_carries_no_cookie() {
        let state = CaptchaState {
            form: "https://www.cpc-power.com/x.php?test=1".into(),
            field: "visualkey".into(),
            hidden: vec![("a".into(), "b".into())],
            referer: "https://www.cpc-power.com/y".into(),
            link: "https://www.cpc-power.com/z".into(),
        };
        let text = serde_json::to_string(&state).unwrap();
        assert!(!text.to_ascii_lowercase().contains("phpsessid"));
        let back: CaptchaState = serde_json::from_str(&text).unwrap();
        assert_eq!(back.field, "visualkey");
        assert!(check_address("https://example.org/x").is_err());
    }

    /// Network: the site's real pages. `cargo test -- --ignored power_smoke`. Stops at the
    /// captcha: it is for a human to answer.
    #[test]
    #[ignore]
    fn power_smoke() {
        let power = CpcPower::new(Client::new());
        let page = power.search(&Query { text: "barbarian".into(), ..Query::default() }, 0).unwrap();
        assert!(!page.entries.is_empty());
        assert!(page.total.unwrap_or(0) > 0);
        let id = &page.entries[0].id;
        let sheet = power.sheet(id).unwrap();
        assert!(!sheet.title.is_empty());
        println!("{sheet:#?}");
        let link = sheet.links.first().expect("a file to download");
        match power.resolve(link).unwrap() {
            Resolved::Captcha(captcha) => {
                assert!(captcha.image.starts_with(&[0x89, b'P', b'N', b'G']));
                println!("captcha of {} bytes, state {}", captcha.image.len(), captcha.state);
            }
            Resolved::File { name, bytes } => println!("a file already: {name} {}", bytes.len()),
            Resolved::Page { url } => panic!("a page: {url}"),
        }
        if let Some(shot) = &sheet.screenshot {
            assert!(!power.image(shot).unwrap().is_empty());
        }
    }
}

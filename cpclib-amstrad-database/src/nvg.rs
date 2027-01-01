//! The CPC archive of NVG (<https://ftp.nvg.ntnu.no/pub/cpc/>) as a [`Catalogue`]: games and
//! utilities, kept since the nineties. There is no search on the server and no captcha: the whole
//! index is one CSV file, `00_table.csv` (a row a file: title, publisher, year, language, type,
//! what to type to start it...), fetched once a week and searched here.
//!
//! The archive has no screenshots, but `cpcpower.csv` gives the number of each file's page on CPC
//! Power, whose pictures are shown.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::catalogue::{Catalogue, Entry, Field, FieldKind, Link, Page, Query, Resolved, Sheet};
use crate::net::{encode, Client};

const ROOT: &str = "https://ftp.nvg.ntnu.no/pub/cpc/";
const TABLE: &str = "00_table.csv";
const PICTURES: &str = "cpcpower.csv";

/// How long the index is kept before it is asked again.
const KEPT: Duration = Duration::from_secs(7 * 24 * 3600);

/// How many productions a page shows.
const PAGE: usize = 20;

/// The choices of the form: what the type of a file (or its folder) starts with.
const TYPES: [(&str, &str); 14] = [
    ("", "All games"),
    ("arcade", "Arcade"),
    ("adventure", "Adventure"),
    ("puzzle", "Puzzle"),
    ("sports", "Sports"),
    ("strategy", "Strategy"),
    ("board", "Board games"),
    ("educational", "Educational"),
    ("compilation", "Compilations"),
    ("cartridge", "Cartridges"),
    ("type-in", "Type-ins"),
    ("utility", "Utilities"),
    ("demo", "Demos"),
    ("all", "Everything"),
];

const LANGUAGES: [(&str, &str); 5] =
    [("", "All"), ("English", "English"), ("French", "French"), ("Spanish", "Spanish"), ("German", "German")];

const ORDERS: [(&str, &str); 3] = [("", "Title"), ("year", "Newest"), ("added", "Last added to NVG")];

/// A file of the archive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// Its path from the root of the archive: what it is called by.
    pub path: String,
    pub title: String,
    /// The other names it is known by.
    pub aliases: String,
    pub publisher: String,
    pub authors: Vec<String>,
    pub year: String,
    pub language: String,
    pub kind: String,
    pub subkind: String,
    pub problems: String,
    pub comments: String,
    /// The RAM it needs (`128K`).
    pub memory: String,
    /// What to type to start it.
    pub run: String,
    /// When it was put there (or changed), as `YYYY-MM-DD` to be sorted.
    pub added: String,
}

/// The rows of a CSV text: fields between commas, quoted when they hold a comma, a quote (doubled)
/// or a line break.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted => quoted = false,
            _ if quoted => field.push(c),
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// The rows by the names of their columns (the first row), whatever their order.
fn table(text: &str) -> (HashMap<String, usize>, Vec<Vec<String>>) {
    let mut rows = parse_csv(text);
    if rows.is_empty() {
        return Default::default();
    }
    let names = rows.remove(0).into_iter().enumerate().map(|(at, name)| (name.trim().to_uppercase(), at)).collect();
    (names, rows)
}

/// A field as the archive means it: `-` and `?` are nothing.
fn meant(text: &str) -> String {
    let text = text.trim();
    if matches!(text, "-" | "?") { String::new() } else { text.to_owned() }
}

/// `dd/mm/yyyy` as `yyyy-mm-dd` (anything else: nothing).
fn sortable(date: &str) -> String {
    let parts: Vec<&str> = date.trim().split('/').collect();
    match parts[..] {
        [day, month, year] if year.len() == 4 => format!("{year}-{month:0>2}-{day:0>2}"),
        _ => String::new(),
    }
}

/// The files of `00_table.csv`.
pub fn parse_table(text: &str) -> Vec<Record> {
    let (names, rows) = table(text);
    rows.iter()
        .filter_map(|row| {
            let field = |name: &str| names.get(name).and_then(|&at| row.get(at)).map_or(String::new(), |f| meant(f));
            let path = field("FILE PATH");
            if path.is_empty() {
                return None;
            }
            let mut authors: Vec<String> = Vec::new();
            for name in ["DEVELOPER", "AUTHOR", "DESIGNER", "ARTIST", "MUSICIAN"] {
                for author in field(name).split([';', '&']).map(str::trim).filter(|a| !a.is_empty()) {
                    if !authors.iter().any(|known| known == author) {
                        authors.push(author.to_owned());
                    }
                }
            }
            let title = field("TITLE");
            let publisher = field("PUBLISHER");
            Some(Record {
                // (some files have only their name)
                title: if title.is_empty() { stem(&path).to_owned() } else { title },
                aliases: [field("ALSO KNOWN AS"), field("ORIGINAL TITLE")]
                    .into_iter()
                    .filter(|name| !name.is_empty())
                    .collect::<Vec<_>>()
                    .join("; "),
                publisher: if publisher.is_empty() { field("COMPANY") } else { publisher },
                authors,
                year: field("YEAR"),
                language: field("LANGUAGE"),
                kind: field("TYPE"),
                subkind: field("SUBTYPE"),
                problems: field("PROBLEMS"),
                comments: field("COMMENTS"),
                memory: field("MEMORY REQUIRED"),
                run: field("RUN COMMAND"),
                added: sortable(&field("UPLOAD DATE")),
                path,
            })
        })
        .collect()
}

/// The pages of CPC Power by the path of the file, of `cpcpower.csv` (0 or nothing: no page).
pub fn parse_pictures(text: &str) -> HashMap<String, u32> {
    let (_, rows) = table(text);
    rows.into_iter()
        .filter_map(|row| {
            let number = row.get(1)?.trim().parse().ok().filter(|&n| n != 0)?;
            Some((row.into_iter().next()?, number))
        })
        .collect()
}

/// `games/arcade/gryzor.zip`: `gryzor`.
fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Text to compare: in capitals, without accents nor punctuation (`Abadía` is found by `abadia`).
fn plain(text: &str) -> String {
    text.chars()
        .flat_map(char::to_uppercase)
        .filter_map(|c| match c {
            'À'..='Å' => Some('A'),
            'Ç' => Some('C'),
            'È'..='Ë' => Some('E'),
            'Ì'..='Ï' => Some('I'),
            'Ñ' => Some('N'),
            'Ò'..='Ö' | 'Ø' => Some('O'),
            'Ù'..='Ü' => Some('U'),
            // (an apostrophe or a dot joins what it is between: `C.R.A.S.H.`, `Ghosts 'n`)
            '\'' | '.' | '\u{2019}' => None,
            c if c.is_alphanumeric() || c == '+' => Some(c),
            _ => Some(' '),
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The address of a file of the archive.
pub fn file_url(path: &str) -> String {
    // (`encode` is for a query, where a space is a `+`)
    format!("{ROOT}{}", path.split('/').map(|part| encode(part).replace('+', "%20")).collect::<Vec<_>>().join("/"))
}

/// The address of the first picture of a page of CPC Power.
pub fn picture_url(number: u32) -> String {
    format!("https://www.cpc-power.com/extra_lire_fichier.php?extra=cpcold&fiche={number}&slot=1&part=A&type=.png")
}

impl Record {
    /// Whether it is what the form asks (`kind`: a value of [`TYPES`]).
    fn is_kind(&self, kind: &str) -> bool {
        let folder = |name: &str| self.path.starts_with(name);
        let of = self.kind.to_lowercase();
        match kind {
            "all" => true,
            "" => folder("games/") || folder("typeins/"),
            "adventure" => folder("games/adventur/") || of.contains("adventure"),
            "demo" => folder("demos/") || of.contains("demo"),
            "utility" => folder("utils/") || of.starts_with("utility"),
            kind => of.starts_with(kind),
        }
    }

    /// How well it answers the words asked: 0 is the title itself, `None` is not at all.
    fn rank(&self, asked: &str) -> Option<u8> {
        if asked.is_empty() {
            return Some(0);
        }
        let title = plain(&self.title);
        let others = plain(&self.aliases);
        let squeezed = |text: &str| text.replace(' ', "");
        if squeezed(&title) == squeezed(asked) {
            Some(0)
        } else if title.starts_with(asked) {
            Some(1)
        } else if title.contains(asked) {
            Some(2)
        } else if others.contains(asked) || squeezed(&title).contains(&squeezed(asked)) {
            Some(3)
        } else {
            // every word somewhere: `gryzor ocean`, the name of an author, a game of a compilation
            let all = format!("{title} {others} {} {} {}", plain(&self.publisher), plain(&self.authors.join(" ")), plain(&self.comments));
            asked.split(' ').all(|word| all.contains(word)).then_some(4)
        }
    }
}

/// The index, searched here.
#[derive(Default)]
pub struct Index {
    records: Vec<Record>,
    pictures: HashMap<String, u32>,
}

impl Index {
    pub fn new(table: &str, pictures: &str) -> Self {
        Self { records: parse_table(table), pictures: parse_pictures(pictures) }
    }

    fn search(&self, query: &Query, page: usize) -> Page {
        let asked = plain(&query.text);
        let (kind, language, order) = (query.field("type"), query.field("language"), query.field("order"));
        let mut found: Vec<(u8, String, &Record)> = self
            .records
            .iter()
            .filter(|r| r.is_kind(kind) && (language.is_empty() || r.language.contains(language)))
            .filter_map(|r| Some((r.rank(&asked)?, plain(&r.title), r)))
            .collect();
        match order {
            // (a year that is not known comes last)
            "year" => found.sort_by(|a, b| b.2.year.cmp(&a.2.year).then_with(|| a.1.cmp(&b.1))),
            "added" => found.sort_by(|a, b| b.2.added.cmp(&a.2.added).then_with(|| a.1.cmp(&b.1))),
            _ => found.sort_by(|a, b| (a.0, &a.1, &a.2.path).cmp(&(b.0, &b.1, &b.2.path))),
        }
        let entries = found
            .iter()
            .skip(page.saturating_mul(PAGE))
            .take(PAGE)
            .map(|(_, _, r)| Entry {
                id: r.path.clone(),
                title: r.title.clone(),
                authors: r.publisher.clone(),
                kind: if r.subkind.is_empty() { r.kind.clone() } else { r.subkind.clone() },
                date: r.year.clone(),
            })
            .collect();
        Page { entries, number: page, more: found.len() > page.saturating_add(1).saturating_mul(PAGE), total: Some(found.len()) }
    }

    fn sheet(&self, id: &str) -> Result<Sheet, String> {
        let r = self.records.iter().find(|r| r.path == id).ok_or_else(|| format!("{id}: not in the index of NVG"))?;
        let mut about = Vec::new();
        for (what, text) in [
            ("Also known as", &r.aliases),
            ("Language", &r.language),
            ("Starts with", &r.run),
            ("Memory", &r.memory),
        ] {
            if !text.is_empty() {
                about.push(format!("{what}: {text}"));
            }
        }
        if !r.problems.is_empty() && r.problems != "No" {
            about.push(format!("Problems: {}", r.problems));
        }
        if !r.comments.is_empty() {
            about.push(format!("\n{}", r.comments));
        }
        let mut authors = r.authors.clone();
        if !r.publisher.is_empty() && !authors.contains(&r.publisher) {
            authors.insert(0, r.publisher.clone());
        }
        Ok(Sheet {
            title: r.title.clone(),
            authors,
            date: r.year.clone(),
            kind: if r.subkind.is_empty() { r.kind.clone() } else { r.subkind.clone() },
            platforms: vec!["Amstrad CPC".to_owned()],
            description: about.join("\n").trim().to_owned(),
            screenshot: self.pictures.get(&r.path).map(|&number| picture_url(number)),
            links: vec![Link {
                label: r.path.rsplit('/').next().unwrap_or(&r.path).to_owned(),
                url: file_url(&r.path),
            }],
            ..Sheet::default()
        })
    }
}

pub struct Nvg {
    client: Arc<Client>,
    index: Mutex<Option<Arc<Index>>>,
}

impl Nvg {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client, index: Mutex::new(None) }
    }

    /// A text of the root of the archive: kept a week, and the one kept when the site does not answer.
    fn text(&self, name: &str) -> Result<String, String> {
        let url = file_url(name);
        let key = format!("nvg:{name}");
        let decoded = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        if let Some(hit) = crate::cache::get(&key, Some(KEPT)) {
            return Ok(decoded(&hit.bytes));
        }
        let asked = self.client.get(&url).and_then(|response| {
            if response.is_web_page() { Err(format!("{url}: a page, not the index")) } else { Ok(response) }
        });
        match asked {
            Ok(response) => {
                crate::cache::put(&key, name, &response.content_type, &response.body);
                Ok(decoded(&response.body))
            }
            Err(error) => crate::cache::get(&key, None).map(|hit| decoded(&hit.bytes)).ok_or(error),
        }
    }

    fn index(&self) -> Result<Arc<Index>, String> {
        // (held while it is fetched: a second search waits for the same index)
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = &*index {
            return Ok(index.clone());
        }
        let table = self.text(TABLE)?;
        // (no pictures is no reason to have no games)
        let made = Arc::new(Index::new(&table, &self.text(PICTURES).unwrap_or_default()));
        if made.records.is_empty() {
            crate::cache::remove(&format!("nvg:{TABLE}"));
            return Err("NVG: nothing could be read in the index".to_owned());
        }
        *index = Some(made.clone());
        Ok(made)
    }
}

impl Catalogue for Nvg {
    fn name(&self) -> &'static str {
        "NVG"
    }

    fn fields(&self) -> Vec<Field> {
        vec![
            Field { key: "type", label: "Type", kind: FieldKind::Choice(TYPES.to_vec()) },
            Field { key: "language", label: "Language", kind: FieldKind::Choice(LANGUAGES.to_vec()) },
            Field { key: "order", label: "Order", kind: FieldKind::Choice(ORDERS.to_vec()) },
        ]
    }

    fn search(&self, query: &Query, page: usize) -> Result<Page, String> {
        Ok(self.index()?.search(query, page))
    }

    fn sheet(&self, id: &str) -> Result<Sheet, String> {
        self.index()?.sheet(id)
    }

    fn resolve(&self, link: &Link) -> Result<Resolved, String> {
        crate::follow::follow(&self.client, &link.url)
    }

    fn image(&self, url: &str) -> Result<Vec<u8>, String> {
        crate::cache::image(&self.client, url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Index {
        let read = |name: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nvg").join(name))
                .unwrap()
        };
        Index::new(&read(TABLE), &read(PICTURES))
    }

    fn asked(text: &str, fields: &[(&str, &str)]) -> Vec<String> {
        let fields = fields.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect();
        index().search(&Query { text: text.to_owned(), fields }, 0).entries.into_iter().map(|e| e.id).collect()
    }

    #[test]
    fn quotes_commas_and_line_breaks_are_read() {
        assert_eq!(
            parse_csv("\u{feff}a,\"b,\"\"c\"\"\"\r\n,\"d\ne\"\nlast"),
            [vec!["a", "b,\"c\""], vec!["", "d\ne"], vec!["last"]]
        );
        assert!(parse_csv("").is_empty());
        assert!(parse_table("").is_empty());
    }

    #[test]
    fn a_game_is_found_by_its_title_first() {
        assert_eq!(asked("gryzor", &[]), ["games/arcade/gryzor.zip"]);
        // the game before the compilation that holds it
        let found = asked("head over heels", &[]);
        assert_eq!(found[0], "games/arcade/headover.zip");
        assert!(found.contains(&"games/packs/magnifi7.zip".to_owned()), "{found:?}");
        // accents, and the words of several fields
        assert_eq!(asked("Abadía", &[]), ["games/adventur/graphic/abadcrim.zip"]);
        assert_eq!(asked("gryzor ocean", &[]), ["games/arcade/gryzor.zip"]);
        assert!(asked("nothing of the sort", &[]).is_empty());
    }

    #[test]
    fn the_form_filters_and_sorts() {
        // the map of a game is not a game
        assert!(!asked("head over heels", &[]).contains(&"gamedocs/maps/hohmaps.zip".to_owned()));
        assert!(asked("head over heels", &[("type", "all")]).contains(&"gamedocs/maps/hohmaps.zip".to_owned()));
        assert_eq!(asked("", &[("type", "demo")]), ["demos/allin3d.zip"]);
        assert_eq!(asked("", &[("language", "Spanish")]), ["games/adventur/graphic/abadcrim.zip"]);
        assert_eq!(asked("", &[("type", "arcade"), ("order", "added")])[0], "games/arcade/gryzor.zip");
    }

    #[test]
    fn the_pages_follow_each_other() {
        let rows: String = (0..45).map(|n| format!("games/g{n:02}.zip,G{n:02}\n")).collect();
        let index = Index::new(&format!("File Path,TITLE\n{rows}"), "");
        let page = |n| index.search(&Query::default(), n);
        assert_eq!((page(0).entries.len(), page(0).more, page(0).total), (20, true, Some(45)));
        assert_eq!((page(2).entries.len(), page(2).more), (5, false));
        assert!(page(usize::MAX).entries.is_empty());
    }

    #[test]
    fn a_sheet_has_the_file_the_picture_and_the_command() {
        let index = index();
        let sheet = index.sheet("games/arcade/gryzor.zip").unwrap();
        assert_eq!((sheet.title.as_str(), sheet.date.as_str()), ("Gryzor", "1987"));
        assert_eq!(sheet.authors[0], "Ocean");
        assert!(sheet.description.contains("Starts with: RUN\"GRYZOR\""), "{}", sheet.description);
        assert_eq!(sheet.links[0].label, "gryzor.zip");
        assert_eq!(sheet.links[0].url, "https://ftp.nvg.ntnu.no/pub/cpc/games/arcade/gryzor.zip");
        assert_eq!(sheet.screenshot, Some(picture_url(144)));
        assert!(index.sheet("games/none.zip").is_err());
        // no page on CPC Power; a file known by its name only
        let demo = index.sheet("demos/allin3d.zip").unwrap();
        assert_eq!((demo.title.as_str(), demo.screenshot), ("allin3d", None));
        assert_eq!(file_url("games/a b#1.zip"), "https://ftp.nvg.ntnu.no/pub/cpc/games/a%20b%231.zip");
    }

    /// The site itself: `cargo test -p cpclib-amstrad-database nvg -- --ignored`.
    #[test]
    #[ignore = "asks the network"]
    fn the_archive_answers() {
        let nvg = Nvg::new(Client::new());
        let found = nvg.search(&Query { text: "gryzor".into(), ..Query::default() }, 0).unwrap();
        let sheet = nvg.sheet(&found.entries[0].id).unwrap();
        let Resolved::File { name, bytes } = nvg.resolve(&sheet.links[0]).unwrap() else { panic!("no file") };
        assert_eq!((name.as_str(), &bytes[..2]), ("gryzor.zip", &b"PK"[..]));
        assert!(!nvg.image(&sheet.screenshot.unwrap()).unwrap().is_empty());
    }
}

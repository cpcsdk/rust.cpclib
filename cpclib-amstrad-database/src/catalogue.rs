//! What every catalogue (Demozoo, Pouet, CPC Power, CPCRulez, NVG) is for the window: a search form,
//! pages of productions, the sheet of one, and what a Run button gets from a link.

use std::collections::BTreeMap;

/// One field of a catalogue's search form.
#[derive(Clone, Debug)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
}

#[derive(Clone, Debug)]
pub enum FieldKind {
    Text,
    /// One of `(value, label)`; the first is the default (usually "all").
    Choice(Vec<(&'static str, &'static str)>),
}

/// A search: the text, and the values of the catalogue's other [`Field`]s by key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub fields: BTreeMap<String, String>,
}

impl Query {
    pub fn field(&self, key: &str) -> &str {
        self.fields.get(key).map_or("", String::as_str)
    }
}

/// A line of the list of productions.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// What the catalogue calls it by (the id of its sheet).
    pub id: String,
    pub title: String,
    /// The authors or the group.
    pub authors: String,
    /// Demo, game, music...
    pub kind: String,
    /// The release date as the catalogue gives it.
    pub date: String,
}

/// A page of results.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// Its number, from 0.
    pub number: usize,
    /// Another page follows.
    pub more: bool,
    /// How many results there are, when the catalogue says.
    pub total: Option<usize>,
}

/// Where a file can be fetched from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub label: String,
    pub url: String,
}

/// The sheet of a production.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sheet {
    pub title: String,
    pub authors: Vec<String>,
    pub date: String,
    pub kind: String,
    pub platforms: Vec<String>,
    pub description: String,
    /// The URL of a screenshot.
    pub screenshot: Option<String>,
    /// The other pictures the site has (a slideshow follows `screenshot`).
    pub more_screenshots: Vec<String>,
    /// The production's own page on the site, to open in a browser.
    pub page_url: Option<String>,
    /// Where the files are: the Run button follows the first, the others are offered.
    pub links: Vec<Link>,
}

/// A captcha to answer before a download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Captcha {
    /// The image to show.
    pub image: Vec<u8>,
    /// What the catalogue needs to send the answer (its page, its form).
    pub state: String,
}

/// What following a link gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// The file.
    File { name: String, bytes: Vec<u8> },
    /// The site wants a captcha answered first (see [`Catalogue::answer`]).
    Captcha(Captcha),
    /// A page, not a file: nothing more could be done with it.
    Page { url: String },
}

/// A catalogue of productions. Every call may take seconds (the network): the window calls them
/// from a thread of its own.
pub trait Catalogue: Send + Sync {
    /// Its name, for the title of the window.
    fn name(&self) -> &'static str;

    /// The search form besides the text.
    fn fields(&self) -> Vec<Field> {
        Vec::new()
    }

    /// The name of the secret (an API key) the catalogue needs, and where to get one.
    fn secret(&self) -> Option<SecretNeed> {
        None
    }

    /// Page `page` (from 0) of the productions `query` finds.
    fn search(&self, query: &Query, page: usize) -> Result<Page, String>;

    /// The sheet of the production `id`.
    fn sheet(&self, id: &str) -> Result<Sheet, String>;

    /// What the link gives: the file, a captcha to answer, or only a page.
    fn resolve(&self, link: &Link) -> Result<Resolved, String>;

    /// The answer of the user to a captcha: the file, or another captcha when it was wrong.
    fn answer(&self, captcha: &Captcha, answer: &str) -> Result<Resolved, String> {
        let _ = (captcha, answer);
        Err("this catalogue has no captcha".to_owned())
    }

    /// A picture (the sheet's screenshot) as bytes.
    fn image(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// A secret a catalogue needs: see [`crate::secrets`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecretNeed {
    /// Its name (`demozoo`).
    pub name: &'static str,
    /// What it is, for the form.
    pub what: &'static str,
    /// Where the user gets one.
    pub help_url: &'static str,
}

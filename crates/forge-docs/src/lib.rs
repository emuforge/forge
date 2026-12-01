//! An emulator's documentation, from the Markdown in its repository's `docs`
//! folder: its pages as HTML, its contents, and what a search looks in. The
//! site puts them in its own pages, so that they look like the rest of it.
//!
//! - `SUMMARY.md` has the contents: a heading starts a part, and a list of
//!   links has the pages, in order. Every other `.md` file is in it once.
//! - `overview.md` is not in the contents: it is the emulator's first page on
//!   the site, which comes before its documentation.
//! - A page starts with its one `#` heading. Headings have GitHub's
//!   addresses, so that a link works there too.
//! - A link to another file is relative. One to a file of the repository
//!   that is not in `docs` goes to GitHub, at the commit the page is from.
//! - It explains the system: `architecture.md`, and pages in `hw` ([`Book::missing`]).
//! - Pictures are PNG, JPEG or WebP files in `docs`.
//!
//! **A page cannot put markup on the site.** It shares its origin with every
//! other emulator, so raw HTML is shown as text, and a link only goes where
//! one may. Comments are left out.
//!
//! What is wrong is in [`Book::problems`], and the rest is still made: an
//! emulator's own check refuses any problem, and one that got through does
//! not stop the site.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use pulldown_cmark::{Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd, html};

/// The largest file, in bytes.
const LARGEST: u64 = 1 << 20;

/// The most files.
const MOST: usize = 1000;

/// The file of [`Book::overview`].
const OVERVIEW: &str = "overview.md";

/// Where documentation comes from, and where its pages are.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    /// The address of the first page. It ends with `/`. The emulator's own
    /// page, with the overview, is the folder above it.
    pub base: &'a str,
    /// The repository on GitHub (`owner/name`).
    pub repository: &'a str,
    /// The commit that the files are from.
    pub commit: &'a str,
}

/// An emulator's documentation.
#[derive(Debug, Default)]
pub struct Book {
    /// Its contents, in order.
    pub contents: Vec<Item>,
    /// Its pages, in the order of the contents.
    pub pages: Vec<Page>,
    /// What the emulator's own page says. Its title is its heading, which its
    /// HTML does not have, so that the site can put something between them.
    pub overview: Option<Page>,
    /// The pictures its pages show, as paths in `docs`.
    pub pictures: BTreeSet<String>,
    /// The files outside `docs` that pages link to: the page's file, and the
    /// path in the repository.
    pub outside: Vec<(String, String)>,
    /// What is wrong, a line each.
    pub problems: Vec<String>,
}

/// A line of the contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// The name of the part that starts here.
    Part(String),
    /// A page.
    Page {
        /// Which of [`Book::pages`].
        index: usize,
        /// How many pages it is under.
        depth: usize,
    },
}

/// A page.
#[derive(Debug)]
pub struct Page {
    /// Its file in `docs` (`hw/xbe.md`).
    pub file: String,
    /// Its address after [`Source::base`] (`hw/xbe/`). The first page has none.
    pub path: String,
    /// What the contents call it. It is text, and not HTML.
    pub title: String,
    /// What it says, as safe HTML.
    pub html: String,
    /// What each heading has under it, for a search.
    pub sections: Vec<Section>,
}

/// A heading, and the text up to the next one. All of it is text, and not HTML.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Section {
    /// The heading's `id`.
    pub id: String,
    /// The heading.
    pub title: String,
    /// The text.
    pub text: String,
}

impl Book {
    /// The documentation in a folder.
    ///
    /// # Errors
    ///
    /// When there is nothing to show: the contents cannot be read, or have no
    /// page that can.
    pub fn load(docs: &Path, source: &Source<'_>) -> Result<Self, String> {
        let mut book = Self::default();
        let mut files = BTreeMap::new();
        walk(docs, "", &mut files, &mut book.problems);
        let summary =
            files.remove("SUMMARY.md").flatten().ok_or("docs/SUMMARY.md cannot be read")?;
        let overview = files.remove(OVERVIEW).flatten();
        let mut texts = book.read_contents(&summary, &files);
        if book.pages.is_empty() {
            return Err("docs/SUMMARY.md has no page that can be read".into());
        }
        for file in files.keys().filter(|f| f.ends_with(".md")) {
            if !book.pages.iter().any(|p| p.file == *file) {
                book.problems.push(format!("docs/{file}: it is not in SUMMARY.md"));
            }
        }
        // It is written as the last page, so that links work to and from it.
        if let Some(text) = &overview {
            book.pages.push(Page {
                file: OVERVIEW.into(),
                path: "../".into(),
                title: String::new(),
                html: String::new(),
                sections: Vec::new(),
            });
            texts.push(text);
        } else {
            book.problems.push(format!(
                "docs/{OVERVIEW}: it cannot be read, and the emulator's page on the site needs it"
            ));
        }
        // Every page's headings are known before the first link is followed.
        let known: BTreeMap<String, Known> = book
            .pages
            .iter_mut()
            .zip(&texts)
            .map(|(page, text)| {
                page.sections = sections(text);
                let ids = page.sections.iter().map(|s| s.id.clone()).collect();
                (page.file.clone(), Known { path: page.path.clone(), ids })
            })
            .collect();
        for (n, text) in texts.iter().enumerate() {
            let mut writer = Writer { source, files: &files, known: &known, book: &mut book, n };
            let html = writer.write(text);
            book.pages[n].html = html;
        }
        if overview.is_some() {
            book.overview = book.pages.pop().map(Page::without_heading);
        }
        Ok(book)
    }

    /// What an emulator's documentation has to have and this has not, a line each. Its own check
    /// refuses that. The site shows what there is.
    #[must_use]
    pub fn missing(&self) -> Vec<String> {
        let has = |wanted: fn(&str) -> bool| self.pages.iter().any(|page| wanted(&page.file));
        let mut missing = Vec::new();
        if !has(|file| file == "architecture.md") {
            missing.push("docs/architecture.md: it has to say how the core is put together, and how its parts run and talk to each other".into());
        }
        if !has(|file| file.starts_with("hw/")) {
            missing.push("docs/hw: it needs pages about the console's hardware and formats".into());
        }
        missing
    }

    /// Reads `SUMMARY.md`, and gives the text of each page in it.
    fn read_contents<'a>(
        &mut self,
        summary: &str,
        files: &'a BTreeMap<String, Option<String>>,
    ) -> Vec<&'a str> {
        let mut texts = Vec::new();
        let (mut depth, mut heading, mut first) = (0usize, false, true);
        let mut link: Option<String> = None;
        let mut words = String::new();
        for event in Parser::new(summary) {
            match event {
                Event::Start(Tag::List(_)) => depth += 1,
                Event::End(TagEnd::List(_)) => depth -= 1,
                Event::Start(Tag::Heading { .. }) => {
                    heading = true;
                    words.clear();
                }
                Event::End(TagEnd::Heading(_)) => {
                    heading = false;
                    // The file's own heading is not a part.
                    if !(first && words == "Summary") {
                        self.contents.push(Item::Part(words.clone()));
                    }
                    first = false;
                }
                Event::Start(Tag::Link { dest_url, .. }) => {
                    link = Some(dest_url.trim_start_matches("./").to_owned());
                    words.clear();
                }
                Event::End(TagEnd::Link) => {
                    let Some(file) = link.take() else { continue };
                    first = false;
                    if file == OVERVIEW {
                        self.problems.push(format!(
                            "docs/SUMMARY.md: {OVERVIEW} is the emulator's page, and not in the contents"
                        ));
                        continue;
                    }
                    let path = address(&file);
                    let text = files.get(&file).filter(|_| file.ends_with(".md"));
                    let Some(Some(text)) = text else {
                        self.problems.push(format!("docs/SUMMARY.md: docs/{file} cannot be read"));
                        continue;
                    };
                    if let Some(other) = self.pages.iter().find(|p| p.path == path) {
                        self.problems.push(format!(
                            "docs/SUMMARY.md: {file} has the same address as {}",
                            other.file
                        ));
                        continue;
                    }
                    self.contents.push(Item::Page {
                        index: self.pages.len(),
                        depth: depth.saturating_sub(1),
                    });
                    self.pages.push(Page {
                        file,
                        path,
                        title: words.clone(),
                        html: String::new(),
                        sections: Vec::new(),
                    });
                    texts.push(text.as_str());
                }
                Event::Text(t) | Event::Code(t) if heading || link.is_some() => words.push_str(&t),
                _ => {}
            }
        }
        if self.pages.first().is_some_and(|p| !p.path.is_empty()) {
            self.problems.push("docs/SUMMARY.md: the first page has to be README.md".into());
        }
        texts
    }
}

impl Page {
    /// This, with its first heading as its title and not in its HTML. One
    /// that does not start with a heading, which is a problem, has no title.
    fn without_heading(mut self) -> Self {
        if let Some((_, rest)) =
            self.html.split_once("</h1>").filter(|(start, _)| start.starts_with("<h1"))
        {
            self.html = rest.trim_start().to_owned();
            self.title = self.sections.first().map_or_else(String::new, |s| s.title.clone());
        }
        self
    }
}

/// Whether a file or folder may have this name, which becomes an address.
fn word(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn is_picture(name: &str) -> bool {
    [".png", ".jpg", ".webp"].iter().any(|end| name.ends_with(end))
}

/// Finds the files of a folder, with the text of each `.md`. A link on the
/// disk is never followed, as the files can be a stranger's.
fn walk(
    dir: &Path,
    under: &str,
    files: &mut BTreeMap<String, Option<String>>,
    problems: &mut Vec<String>,
) {
    let mut entries: Vec<_> = match fs::read_dir(dir) {
        Ok(entries) => entries.flatten().collect(),
        Err(e) => return problems.push(format!("docs/{under}: {e}")),
    };
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = format!("{under}{name}");
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            problems.push(format!("docs/{path}: it cannot be read"));
            continue;
        };
        let wrong = if !word(&name) {
            "a name has only A to Z, a to z, 0 to 9, - _ and ."
        } else if meta.is_dir() {
            walk(&entry.path(), &format!("{path}/"), files, problems);
            continue;
        } else if !meta.is_file() {
            "it is not a file"
        } else if !name.ends_with(".md") && !is_picture(&name) {
            "only .md, .png, .jpg and .webp files can be here"
        } else if meta.len() > LARGEST {
            "it is larger than 1 MiB"
        } else if files.len() >= MOST {
            "there are too many files"
        } else if is_picture(&name) {
            files.insert(path, None);
            continue;
        } else if let Ok(text) = fs::read_to_string(entry.path()) {
            files.insert(path, Some(text));
            continue;
        } else {
            "it is not text"
        };
        problems.push(format!("docs/{path}: {wrong}"));
    }
}

/// A page's address after the base, from its file.
fn address(file: &str) -> String {
    let stem = file.strip_suffix(".md").unwrap_or(file);
    match stem.strip_suffix("README") {
        Some(folder) if folder.is_empty() || folder.ends_with('/') => folder.to_owned(),
        _ => format!("{stem}/"),
    }
}

fn parse(text: &str) -> Parser<'_> {
    Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH)
}

/// A heading's address, as GitHub makes it.
fn slug(title: &str, used: &mut BTreeMap<String, usize>) -> String {
    let base: String = title
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c => c.is_alphanumeric().then_some(c),
        })
        .collect();
    let mut id = base.clone();
    while used.contains_key(&id) {
        let n = used.entry(base.clone()).or_insert(0);
        *n += 1;
        id = format!("{base}-{n}");
    }
    used.insert(id.clone(), 0);
    id
}

/// A page's headings, each with its text.
fn sections(text: &str) -> Vec<Section> {
    let (mut all, mut used) = (Vec::<Section>::new(), BTreeMap::new());
    let mut heading = false;
    for event in parse(text) {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                heading = true;
                all.push(Section::default());
            }
            Event::End(TagEnd::Heading(_)) => {
                heading = false;
                if let Some(last) = all.last_mut() {
                    last.id = slug(&last.title, &mut used);
                }
            }
            Event::Text(t) | Event::Code(t) => match all.last_mut() {
                Some(last) if heading => last.title.push_str(&t),
                Some(last) => last.text.push_str(&t),
                None => {}
            },
            Event::SoftBreak
            | Event::HardBreak
            | Event::End(
                TagEnd::Paragraph | TagEnd::Item | TagEnd::TableCell | TagEnd::CodeBlock,
            ) => {
                if let Some(last) = all.last_mut() {
                    let to = if heading { &mut last.title } else { &mut last.text };
                    if !to.is_empty() && !to.ends_with(' ') {
                        to.push(' ');
                    }
                }
            }
            _ => {}
        }
    }
    for section in &mut all {
        section.text = section.text.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    all
}

/// What a link to a page needs.
struct Known {
    path: String,
    ids: BTreeSet<String>,
}

/// Makes one page's HTML.
struct Writer<'a> {
    source: &'a Source<'a>,
    files: &'a BTreeMap<String, Option<String>>,
    known: &'a BTreeMap<String, Known>,
    book: &'a mut Book,
    n: usize,
}

impl Writer<'_> {
    fn file(&self) -> String {
        self.book.pages[self.n].file.clone()
    }

    fn problem(&mut self, what: &str) {
        let line = format!("docs/{}: {what}", self.file());
        self.book.problems.push(line);
    }

    fn write(&mut self, text: &str) -> String {
        let ids: Vec<String> =
            self.book.pages[self.n].sections.iter().map(|s| s.id.clone()).collect();
        let mut ids = ids.into_iter();
        let mut out: Vec<Event<'_>> = Vec::new();
        // Whether each open link or picture is kept. What is in it always is.
        let mut kept = Vec::new();
        let mut block: Option<String> = None;
        let mut titles = 0;
        if !matches!(
            parse(text).find(|e| !matches!(
                e,
                Event::Start(Tag::HtmlBlock) | Event::Html(_) | Event::End(TagEnd::HtmlBlock)
            )),
            Some(Event::Start(Tag::Heading { level: HeadingLevel::H1, .. }))
        ) {
            self.problem("it does not start with a # heading");
        }
        for event in parse(text) {
            match event {
                Event::Start(Tag::Heading { level, .. }) => {
                    titles += usize::from(level == HeadingLevel::H1);
                    let id = ids.next().map(Into::into);
                    out.push(Event::Start(Tag::Heading {
                        level,
                        id,
                        classes: Vec::new(),
                        attrs: Vec::new(),
                    }));
                }
                Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
                    let to = if link_type == LinkType::Email {
                        Ok(dest_url.to_string())
                    } else {
                        self.link(&dest_url)
                    };
                    kept.push(to.is_ok());
                    match to {
                        Ok(to) => out.push(Event::Start(Tag::Link {
                            link_type,
                            dest_url: to.into(),
                            title,
                            id,
                        })),
                        Err(why) => self.problem(&format!("{dest_url}: {why}")),
                    }
                }
                Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
                    let from = self.picture(&dest_url);
                    kept.push(from.is_ok());
                    match from {
                        Ok(from) => out.push(Event::Start(Tag::Image {
                            link_type,
                            dest_url: from.into(),
                            title,
                            id,
                        })),
                        Err(why) => self.problem(&format!("{dest_url}: {why}")),
                    }
                }
                Event::End(TagEnd::Link | TagEnd::Image) => {
                    if kept.pop() == Some(true) {
                        out.push(event);
                    }
                }
                // A wide table scrolls by itself, and not the page.
                Event::Start(Tag::Table(_)) => {
                    out.push(Event::Html("<div class=\"wide\">".into()));
                    out.push(event);
                }
                Event::End(TagEnd::Table) => {
                    out.push(event);
                    out.push(Event::Html("</div>\n".into()));
                }
                Event::Start(Tag::HtmlBlock) => block = Some(String::new()),
                Event::End(TagEnd::HtmlBlock) => {
                    if let Some(html) = block.take().filter(|html| !self.is_comment(html)) {
                        out.push(Event::Start(Tag::Paragraph));
                        out.push(Event::Text(html.into()));
                        out.push(Event::End(TagEnd::Paragraph));
                    }
                }
                Event::Html(html) | Event::InlineHtml(html) => match &mut block {
                    Some(block) => block.push_str(&html),
                    None if self.is_comment(&html) => {}
                    None => out.push(Event::Text(html)),
                },
                event => out.push(event),
            }
        }
        if titles > 1 {
            self.problem("it has more than one # heading");
        }
        let mut page = String::new();
        html::push_html(&mut page, out.into_iter());
        page
    }

    /// Whether raw HTML is one comment. Anything else is a problem.
    fn is_comment(&mut self, html: &str) -> bool {
        let html = html.trim();
        let comment = html.strip_prefix("<!--").and_then(|rest| rest.split_once("-->"));
        if comment.is_some_and(|(_, after)| after.is_empty()) {
            return true;
        }
        let start: String = html.chars().take(40).collect();
        self.problem(&format!("{start}: HTML is shown as text; put it in `backticks`"));
        false
    }

    /// The path in the repository that a relative link on this page goes to.
    fn resolve(&self, to: &str) -> Result<String, &'static str> {
        if to.starts_with('/') {
            return Err("write a whole address, or one relative to this file");
        }
        let file = format!("docs/{}", self.file());
        let mut path: Vec<&str> = file.split('/').collect();
        path.pop();
        for part in to.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    path.pop().ok_or("it is outside the repository")?;
                }
                part if word(part) => path.push(part),
                _ => return Err("it is not a link that can be followed"),
            }
        }
        Ok(path.join("/"))
    }

    fn link(&mut self, to: &str) -> Result<String, &'static str> {
        let lower = to.to_ascii_lowercase();
        if ["https://", "http://", "mailto:"].iter().any(|s| lower.starts_with(s)) {
            return Ok(to.to_owned());
        }
        let (path, heading) = to.split_once('#').map_or((to, None), |(p, h)| (p, Some(h)));
        let target =
            if path.is_empty() { format!("docs/{}", self.file()) } else { self.resolve(path)? };
        let Source { base, repository, commit } = *self.source;
        let Some(file) = target.strip_prefix("docs/") else {
            if target.is_empty() || target == "docs" {
                return Err("link to a file");
            }
            let end = heading.map_or_else(String::new, |h| format!("#{h}"));
            self.book.outside.push((self.file(), target.clone()));
            return Ok(format!("https://github.com/{repository}/blob/{commit}/{target}{end}"));
        };
        let known = self.known.get(file).ok_or("there is no such page")?;
        match heading {
            Some(h) if !known.ids.contains(h) => Err("the page has no such heading"),
            Some(h) if path.is_empty() => Ok(format!("#{h}")),
            Some(h) => Ok(format!("{base}{}#{h}", known.path)),
            None => Ok(format!("{base}{}", known.path)),
        }
    }

    fn picture(&mut self, from: &str) -> Result<String, &'static str> {
        let target = self.resolve(from)?;
        let file = target
            .strip_prefix("docs/")
            .filter(|f| is_picture(f) && self.files.contains_key(*f))
            .ok_or("there is no such .png, .jpg or .webp file in docs")?;
        self.book.pictures.insert(file.to_owned());
        Ok(format!("{}{file}", self.source.base))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A folder of its own for each test, which goes when the test ends. It
    /// has an overview unless a test has its own.
    struct Docs(PathBuf);

    impl Docs {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("forge-docs-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for (file, text) in [(OVERVIEW, "# Emu")].iter().chain(files) {
                let path = dir.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            Self(dir)
        }

        fn load(&self) -> Book {
            let source = Source { base: "/emulators/emu/docs/", repository: "o/emu", commit: "c0" };
            Book::load(&self.0, &source).unwrap()
        }
    }

    impl Drop for Docs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The book of one page.
    fn page(name: &str, text: &str) -> Book {
        let text = format!("# Page\n\n{text}\n");
        Docs::new(name, &[("SUMMARY.md", "[Page](README.md)"), ("README.md", &text)]).load()
    }

    #[test]
    fn the_contents_have_parts_and_pages_in_order() {
        let docs = Docs::new(
            "contents",
            &[
                (
                    "SUMMARY.md",
                    "# Summary\n\n[emu](README.md)\n\n# Hardware\n\n- [The `CPU`](hw/cpu.md)\n  - [Timing](hw/timing.md)\n\n---\n\n[Last](last.md)\n",
                ),
                ("README.md", "# emu"),
                ("hw/cpu.md", "# CPU"),
                ("hw/timing.md", "# Timing"),
                ("last.md", "# Last"),
            ],
        );
        let book = docs.load();
        assert_eq!(book.problems, [""; 0]);
        assert_eq!(
            book.contents,
            [
                Item::Page { index: 0, depth: 0 },
                Item::Part("Hardware".into()),
                Item::Page { index: 1, depth: 0 },
                Item::Page { index: 2, depth: 1 },
                Item::Page { index: 3, depth: 0 },
            ]
        );
        let pages: Vec<_> = book.pages.iter().map(|p| (&*p.path, &*p.title)).collect();
        assert_eq!(
            pages,
            [("", "emu"), ("hw/cpu/", "The CPU"), ("hw/timing/", "Timing"), ("last/", "Last")]
        );
    }

    #[test]
    fn the_overview_is_a_page_of_its_own_before_the_documentation() {
        let docs = Docs::new(
            "overview",
            &[
                ("SUMMARY.md", "[emu](README.md)"),
                ("README.md", "# emu\n\n[a](overview.md) [b](overview.md#whose-work-it-is)"),
                (
                    OVERVIEW,
                    "<!-- c -->\n\n# The `A` & <b>\n\nWords.\n\n## Whose work it is\n\n[c](README.md#emu) [d](../ATTRIBUTION.md)",
                ),
            ],
        );
        let book = docs.load();
        assert_eq!(
            book.problems,
            ["docs/overview.md: <b>: HTML is shown as text; put it in `backticks`"]
        );
        assert_eq!((book.pages.len(), book.contents.len()), (1, 1));
        for to in ["/emulators/emu/docs/../", "/emulators/emu/docs/../#whose-work-it-is"] {
            assert!(book.pages[0].html.contains(&format!("href=\"{to}\"")), "{to}");
        }
        let overview = book.overview.unwrap();
        assert_eq!(overview.title, "The A & ");
        assert!(overview.html.starts_with("<p>Words.</p>"), "{}", overview.html);
        assert!(overview.html.contains("<h2 id=\"whose-work-it-is\">"));
        for to in ["/emulators/emu/docs/#emu", "https://github.com/o/emu/blob/c0/ATTRIBUTION.md"] {
            assert!(overview.html.contains(&format!("href=\"{to}\"")), "{to}");
        }
    }

    #[test]
    fn an_emulator_has_an_overview_that_starts_with_a_heading_and_is_not_in_the_contents() {
        let summary = ("SUMMARY.md", "[emu](README.md)\n- [Overview](overview.md)");
        let docs = Docs::new("listed", &[summary, ("README.md", "# emu"), (OVERVIEW, "Words.")]);
        let book = docs.load();
        assert_eq!(book.problems.len(), 2, "{:?}", book.problems);
        let overview = book.overview.unwrap();
        assert_eq!((&*overview.title, &*overview.html), ("", "<p>Words.</p>\n"));

        let docs =
            Docs::new("missing", &[("SUMMARY.md", "[emu](README.md)"), ("README.md", "# emu")]);
        fs::remove_file(docs.0.join(OVERVIEW)).unwrap();
        let book = docs.load();
        assert_eq!((book.problems.len(), book.pages.len()), (1, 1), "{:?}", book.problems);
        assert!(book.overview.is_none());
    }

    #[test]
    fn documentation_explains_the_system() {
        let docs = Docs::new("thin", &[("SUMMARY.md", "[emu](README.md)"), ("README.md", "# emu")]);
        let book = docs.load();
        assert_eq!((book.problems.len(), book.missing().len()), (0, 2), "{:?}", book.missing());

        let files = [
            ("SUMMARY.md", "[emu](README.md)\n- [A](architecture.md)\n- [CPU](hw/cpu.md)"),
            ("README.md", "# emu"),
            ("architecture.md", "# A"),
            ("hw/cpu.md", "# CPU"),
        ];
        assert_eq!(Docs::new("whole", &files).load().missing(), [""; 0]);
    }

    #[test]
    fn links_go_to_pages_headings_and_the_repository() {
        let docs = Docs::new(
            "links",
            &[
                ("SUMMARY.md", "[emu](README.md)\n- [CPU](hw/cpu.md)"),
                (
                    "README.md",
                    "# emu\n\n[a](hw/cpu.md#the-fast-one-2x) [b](#emu) [c](https://x.org/)",
                ),
                (
                    "hw/cpu.md",
                    "# CPU\n\n## The *fast* one (2x)\n\n[d](../README.md) [e](../../ROADMAP.md#next)",
                ),
            ],
        );
        let book = docs.load();
        assert_eq!(book.problems, [""; 0]);
        for to in ["/emulators/emu/docs/hw/cpu/#the-fast-one-2x", "#emu", "https://x.org/"] {
            assert!(book.pages[0].html.contains(&format!("href=\"{to}\"")), "{to}");
        }
        assert!(book.pages[1].html.contains("<h2 id=\"the-fast-one-2x\">"));
        for to in ["/emulators/emu/docs/", "https://github.com/o/emu/blob/c0/ROADMAP.md#next"] {
            assert!(book.pages[1].html.contains(&format!("href=\"{to}\"")), "{to}");
        }
        assert_eq!(book.outside, [("hw/cpu.md".into(), "ROADMAP.md".into())]);
    }

    #[test]
    fn a_link_that_goes_nowhere_is_a_problem_and_its_text_stays() {
        for to in [
            "no.md",
            "README.md#no",
            "#no",
            "/emulators/",
            "//x.org/",
            "../../x.md",
            "javascript:alert(1)",
            "JavaScript&#58;alert(1)",
            "data:text/html,x",
            "a\\b",
            ".",
        ] {
            let book = page("nowhere", &format!("[words](<{to}>)"));
            assert_eq!(book.problems.len(), 1, "{to}: {:?}", book.problems);
            assert!(book.pages[0].html.contains("<p>words</p>"), "{to}: {}", book.pages[0].html);
        }
    }

    #[test]
    fn html_is_shown_as_text_and_comments_are_left_out() {
        for html in [
            "<script>alert(1)</script>",
            "a <b onclick=\"x\">b</b>",
            "<div>\n\n*a*\n\n</div>",
            "<!-- a --><script>alert(1)</script>",
            "a <!-- b --> <img src=x>",
            "```x\"><script>\na\n```\n\n<i>",
            "<style>\n* {}\n</style>",
        ] {
            let book = page("html", html);
            assert!(!book.problems.is_empty(), "{html}");
            let made = &book.pages[0].html;
            for tag in ["<script", "<b ", "<div", "<img", "<i>", "<style"] {
                assert!(!made.contains(tag), "{html}: {made}");
            }
        }
        let book = page("comment", "a <!-- one --> b\n\n<!-- two\nlines -->\n\n`<disc>`");
        assert_eq!(book.problems, [""; 0]);
        assert!(!book.pages[0].html.contains("!--"));
        assert!(book.pages[0].html.contains("<code>&lt;disc&gt;</code>"));
    }

    #[test]
    fn a_table_scrolls_and_same_headings_have_their_own_addresses() {
        let book =
            page("table", "## A\n\n| x | y |\n|---|---|\n| 1 | 2 |\n\n## A\n\n## A 1\n\nlast");
        assert!(book.pages[0].html.contains("<div class=\"wide\"><table>"));
        let ids: Vec<_> = book.pages[0].sections.iter().map(|s| &*s.id).collect();
        assert_eq!(ids, ["page", "a", "a-1", "a-1-1"]);
        assert_eq!(book.pages[0].sections[1].text, "x y 1 2");
        assert_eq!(book.pages[0].sections[3].text, "last");
    }

    #[test]
    fn only_pictures_in_docs_are_shown() {
        let docs = Docs::new(
            "pictures",
            &[
                ("SUMMARY.md", "[emu](README.md)"),
                ("README.md", "# emu\n\n![a](img/a.png) ![b](https://x.org/b.png) ![c](c.svg)"),
                ("img/a.png", "png"),
                ("img/unused.png", "png"),
                ("c.svg", "<svg/>"),
            ],
        );
        let book = docs.load();
        assert_eq!(book.pictures, BTreeSet::from(["img/a.png".into()]));
        assert!(book.pages[0].html.contains("src=\"/emulators/emu/docs/img/a.png\" alt=\"a\""));
        assert_eq!(book.pages[0].html.matches("<img").count(), 1);
        assert_eq!(book.problems.len(), 3, "{:?}", book.problems);
    }

    #[test]
    fn what_is_wrong_with_the_files_is_said_and_the_rest_is_made() {
        let docs = Docs::new(
            "files",
            &[
                (
                    "SUMMARY.md",
                    "[emu](README.md)\n- [No](no.md)\n- [Again](README.md)\n- [Out](../x.md)",
                ),
                ("README.md", "# emu"),
                ("lost.md", "# Lost"),
                ("a b.md", "# Name"),
                ("run.sh", ""),
            ],
        );
        let book = docs.load();
        assert_eq!(book.pages.len(), 1);
        assert_eq!(book.problems.len(), 6, "{:?}", book.problems);
        for (name, text) in [("none", "text\n\n# Late"), ("two", "# One\n\n# Two")] {
            let files = [("SUMMARY.md", "[emu](README.md)"), ("README.md", text)];
            assert_eq!(Docs::new(name, &files).load().problems.len(), 1, "{name}");
        }
        let source = Source { base: "/", repository: "o/emu", commit: "c0" };
        assert!(Book::load(&Docs::new("empty", &[("SUMMARY.md", "")]).0, &source).is_err());
        assert!(Book::load(Path::new("/nowhere"), &source).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_on_the_disk_is_not_followed() {
        let docs = Docs::new(
            "symlink",
            &[("SUMMARY.md", "[emu](README.md)\n- [x](x.md)"), ("README.md", "# emu")],
        );
        std::os::unix::fs::symlink("/etc/hostname", docs.0.join("x.md")).unwrap();
        std::os::unix::fs::symlink("/etc", docs.0.join("folder")).unwrap();
        let book = docs.load();
        assert_eq!(book.pages.len(), 1);
        assert_eq!(book.problems.len(), 3, "{:?}", book.problems);
    }
}

//! A list of games, which each lab has as `games.tsv`.
//!
//! It has a line for each release, with a tab between its seven fields. `#` starts a comment:
//!
//! 1. what identifies the game: 40 hexadecimal digits, such as a SHA-1 of its data;
//! 2. the title's id, which never changes once it is published;
//! 3. the release, which ends with the first 8 digits of the first field;
//! 4. the title's name;
//! 5. its publisher, which can be empty;
//! 6. other names, with `|` between them;
//! 7. `no-pictures` if the title's pictures may not be shown, as it is for adults.
//!
//! A game is known by what is in it and not by its file's name, so everyone's results are about
//! the same releases, and nothing else is run or published. The list has no game data. It only
//! has what the harness's `guides/rules.md` allows.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use forge_lab::data::Title;

/// A release of a title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Game {
    /// The title's id.
    pub id: &'static str,
    /// What tells this release from others.
    pub release: &'static str,
    /// The title's name.
    pub name: &'static str,
    publisher: &'static str,
    aliases: &'static str,
    pictures: bool,
}

impl Game {
    /// What the database has of the title.
    #[must_use]
    pub fn title(&self) -> Title {
        Title {
            id: self.id.into(),
            name: self.name.into(),
            aliases: self.aliases.split('|').filter(|a| !a.is_empty()).map(Into::into).collect(),
            publisher: self.publisher.into(),
            pictures: self.pictures,
            known: Vec::new(),
        }
    }
}

fn lines(list: &'static str) -> impl Iterator<Item = &'static str> {
    list.lines().filter(|line| !line.starts_with('#') && !line.is_empty())
}

/// Every release in a list, by what identifies its game. A line that is not as it should be is
/// left out, which [`check`] finds.
#[must_use]
pub fn all(list: &'static str) -> BTreeMap<&'static str, Game> {
    lines(list).filter_map(read).collect()
}

fn read(line: &'static str) -> Option<(&'static str, Game)> {
    let fields: Vec<_> = line.split('\t').collect();
    let [key, id, release, name, publisher, aliases, pictures] = fields[..] else { return None };
    let pictures = match pictures {
        "" => true,
        "no-pictures" => false,
        _ => return None,
    };
    Some((key, Game { id, release, name, publisher, aliases, pictures }))
}

/// Checks a list. Each lab has a test that calls it.
///
/// # Errors
/// The first thing that is wrong.
pub fn check(list: &'static str) -> Result<(), String> {
    let games = all(list);
    if games.len() != lines(list).count() {
        return Err("a line does not have seven fields, or a game is there twice".into());
    }
    let word = |s: &str| {
        (1..=64).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let (mut folders, mut titles) = (BTreeSet::new(), BTreeMap::new());
    for (key, game) in games {
        let is_key = key.len() == 40
            && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !(is_key && word(game.id) && word(game.release) && game.release.ends_with(&key[..8])) {
            return Err(format!("{key}: a field is not as it should be"));
        }
        // With a picture's name, it has to be a name that a plain tar takes
        let folder = format!("{}-{}", game.id, game.release);
        if folder.len() >= 90 || !folders.insert(folder) {
            return Err(format!("{key}: its id and release are too long, or there twice"));
        }
        let title = game.title();
        if *titles.entry(game.id).or_insert_with(|| title.clone()) != title {
            return Err(format!("{key}: {} is not the same in all of its lines", game.id));
        }
    }
    Ok(())
}

/// How sets of games name files that are the console maker's or a chip maker's own, and no
/// games. **They are never opened,** not even to find out what they are: no emulator needs them.
const NO_GAMES: [&str; 2] = ["[bios]", "(enhancement chip)"];

/// Whether a file or folder has such a name.
fn is_no_game(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    NO_GAMES.iter().any(|mark| name.contains(mark))
}

/// The files at `path` that could be games, in a ZIP or not: itself, or those in the folder and
/// below. What [`NO_GAMES`] names is left out of a folder, and refused by itself.
pub(crate) fn find(path: &Path, kinds: &[&str], found: &mut Vec<PathBuf>) -> Result<(), String> {
    if is_no_game(path) {
        return Err(format!(
            "{}: its name says that it is no game, so it is not opened",
            path.display()
        ));
    }
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    if !path.is_dir() {
        std::fs::metadata(path).map_err(fail)?;
        found.push(path.to_owned());
        return Ok(());
    }
    for entry in std::fs::read_dir(path).map_err(fail)? {
        let path = entry.map_err(fail)?.path();
        let is_game = path.extension().is_some_and(|end| {
            end.eq_ignore_ascii_case("zip") || kinds.iter().any(|k| end.eq_ignore_ascii_case(k))
        });
        if !is_no_game(&path) && (path.is_dir() || is_game) {
            find(&path, kinds, found)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709\ta\tworld-da39a3ee\tA\t\tB|C\t";

    #[test]
    fn a_makers_own_file_is_never_opened() {
        let folder = std::env::temp_dir().join(format!("forge-sweep-{}", std::process::id()));
        let names = [
            "A (Japan).zip",
            "B (World).sfc",
            "[BIOS] C (Japan).zip",
            "D (USA) [bios].sfc",
            "E (World) (Enhancement Chip).zip",
            "[BIOS] folder/F.sfc",
            "folder/G.sfc",
            "folder/H.txt",
        ];
        for name in names {
            let path = folder.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, name).unwrap();
        }
        let mut found = Vec::new();
        find(&folder, &["sfc"], &mut found).unwrap();
        found.sort();
        let games = ["A (Japan).zip", "B (World).sfc", "folder/G.sfc"].map(|n| folder.join(n));
        assert_eq!(found, games);
        // One that is named by itself is refused, also when it is not there at all. So this does
        // not look at the file, and only at its name.
        for name in &names[2..6] {
            let mut found = Vec::new();
            for path in [folder.join(name), folder.join("nowhere").join(name)] {
                let last = if name.contains('/') { path.parent().unwrap() } else { &path };
                let error = find(last, &["sfc"], &mut found).unwrap_err();
                assert!(error.ends_with("so it is not opened"), "{error}");
            }
            assert!(found.is_empty());
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_line_has_a_release_and_its_title() {
        let list: &'static str = Box::leak(format!("# A comment\n{A}no-pictures\n").into());
        check(list).unwrap();
        let title = all(list).into_values().next().unwrap().title();
        assert_eq!((&*title.id, &*title.name, title.pictures), ("a", "A", false));
        assert_eq!(title.aliases, ["B", "C"]);
    }

    #[test]
    fn a_list_that_is_wrong_is_found() {
        let wrong = |text: String| check(Box::leak(text.into())).unwrap_err();
        let key = "0000000000000000000000000000000000000001";
        wrong(format!("{A}\n{A}"));
        wrong(format!("{A}yes"));
        wrong(A[..A.len() - 2].into());
        wrong(A.replace("world-da39a3ee", "world-da39a3ef"));
        wrong(A.replace("\ta\t", "\tA\t"));
        wrong(A.replace("da39a3ee5e6b", "DA39A3EE5E6B").replace("-da39a3ee", "-DA39A3EE"));
        wrong(format!("{A}\n{key}\ta\tusa-00000000\tAnother name\t\tB|C\t"));
        wrong(A.replace("world", &"w".repeat(90)));
    }
}

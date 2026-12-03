//! What the hub publishes and the site reads, under `/hub/api/v1/`.
//!
//! | File | What |
//! |---|---|
//! | `emulators.json` | a list of [`Summary`] |
//! | `<emulator>/titles.json` | a list of [`Entry`]: enough to list and search |
//! | `<emulator>/titles/<id>.json` | a [`Detail`] |
//! | `site.json` | a list of [`Everything`]: one file to make the site from |
//!
//! All of it is made from the databases ([`crate::data`]) and can be made
//! again.

use serde::{Deserialize, Serialize};

use crate::data::{Emulator, Host, Run};
use crate::report::{Outcome, Stage};

/// An emulator and how its titles do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    /// The emulator.
    pub emulator: Emulator,
    /// How many titles have a name.
    pub titles: usize,
    /// How many have been run.
    pub tested: usize,
    /// How many of those were still running when their time was up, with a
    /// picture.
    pub lasted: usize,
    /// How many did better in the run before.
    pub broke: usize,
    /// How many batches there are.
    pub batches: usize,
    /// The newest batch's day.
    pub updated: Option<String>,
    /// The newest batch's commit.
    pub commit: Option<String>,
}

/// A title, to be listed and searched.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// What else it is called.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Its publisher.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    /// The furthest it was shown to get. Nothing when it was never run.
    pub stage: Option<Stage>,
    /// How its newest run ended.
    pub outcome: Option<Outcome>,
    /// Why, when the emulator stopped it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// Whether something broke: for any release, the newest run did worse than
    /// the one before it on the same backend and kind of host.
    pub broke: bool,
    /// The picture to list it with: an address without `.webp` or
    /// `-small.webp` at its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    /// Whether its pictures may be shown ([`crate::data::Title::pictures`]): off for what is for
    /// adults. A front end then shows no picture of it from anywhere, not only none of ours.
    #[serde(default = "crate::data::yes", skip_serializing_if = "crate::data::is_yes")]
    pub pictures: bool,
    /// The day of its newest run. Nothing when it was never run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
}

/// A run, with what its batch says of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Result {
    /// The batch.
    pub batch: String,
    /// Its day.
    pub date: String,
    /// The emulator's commit.
    pub commit: String,
    /// The host.
    pub host: Host,
    /// The run.
    pub run: Run,
}

/// Everything about a title.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Detail {
    /// What is listed.
    pub entry: Entry,
    /// What is known to be wrong with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known: Vec<crate::data::Known>,
    /// Its pictures, as [`Entry::picture`] is given.
    pub pictures: Vec<String>,
    /// Its newest runs, the newest first.
    pub results: Vec<Result>,
}

/// An emulator with all its titles, by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Everything {
    /// The emulator.
    pub summary: Summary,
    /// Its titles.
    pub titles: Vec<Detail>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_says_when_its_pictures_may_not_be_shown_and_its_newest_day() {
        let old: Entry = serde_json::from_str(
            r#"{"id": "a", "name": "A", "stage": null, "outcome": null, "broke": false}"#,
        )
        .expect("an entry of before");
        assert!(old.pictures);
        assert_eq!(old.date, None);
        assert!(!serde_json::to_string(&old).expect("JSON").contains("pictures"));
        let adult = Entry { pictures: false, date: Some("2026-11-30".into()), ..old };
        let text = serde_json::to_string(&adult).expect("JSON");
        assert!(text.contains(r#""pictures":false"#) && text.contains(r#""date":"2026-11-30""#));
    }
}

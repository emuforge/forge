//! What the hub publishes and the site reads, under `/hub/api/v1/`.
//!
//! [`ENDPOINTS`] lists what it serves, and what each gives. The hub describes them in an OpenAPI
//! document ([`openapi`], with the `schema` feature) made from these types and their comments, and
//! a page of documentation made from that, so what is described is what is served.
//!
//! All of it is made from the databases ([`crate::data`]) and can be made
//! again.

use serde::{Deserialize, Serialize};

use crate::data::{Emulator, Host, Run};
use crate::report::{Outcome, Stage};

/// An emulator and how its titles do.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Everything {
    /// The emulator.
    pub summary: Summary,
    /// Its titles.
    pub titles: Vec<Detail>,
}

/// When the hub made the API, and how much it has.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// When the hub made it, in UTC: `YYYY-MM-DDTHH:MM:SSZ`.
    pub made: String,
    /// How many emulators there are.
    pub emulators: usize,
    /// How many titles they have together.
    pub titles: usize,
    /// How many batches of results they have together.
    pub batches: usize,
    /// The day of the newest batch of any emulator. Nothing when there is none.
    pub updated: Option<String>,
}

/// What an endpoint gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gives {
    /// A [`Status`].
    Status,
    /// A list of [`Summary`].
    Summaries,
    /// A list of [`Entry`].
    Entries,
    /// A [`Detail`].
    Detail,
    /// A list of [`Everything`].
    Everything,
}

/// One file that the hub serves, under `/hub/api/v1/`.
#[derive(Clone, Copy, Debug)]
pub struct Endpoint {
    /// Its name, for programs.
    pub id: &'static str,
    /// The group it is shown in.
    pub group: &'static str,
    /// Its path, with `{emulator}` and `{id}` where they go.
    pub path: &'static str,
    /// What it is, in a few words.
    pub summary: &'static str,
    /// What it is, in full.
    pub about: &'static str,
    /// What it gives.
    pub gives: Gives,
}

/// What `{emulator}` and `{id}` are in a path.
pub const PARAMETERS: [(&str, &str); 2] = [
    ("emulator", "An emulator's id, as `emulators.json` has it, such as `sgemu`."),
    ("id", "A title's id, as the emulator's `titles.json` has it, such as `monaco-gp`."),
];

/// Every file that the hub serves.
pub const ENDPOINTS: [Endpoint; 5] = [
    Endpoint {
        id: "getStatus",
        group: "Service",
        path: "/status.json",
        summary: "When the data was made",
        about: "When the hub last made the API, and how much it has. It is made again every 15 minutes, when the hub changes, and when its workflow is run by hand, from every emulator's compatibility database.",
        gives: Gives::Status,
    },
    Endpoint {
        id: "getEmulators",
        group: "Emulators",
        path: "/emulators.json",
        summary: "Every emulator",
        about: "Every emulator, with its console, its repository and how its titles do: how many there are, how many were tested, kept running or may have broken, and its newest results.",
        gives: Gives::Summaries,
    },
    Endpoint {
        id: "getTitles",
        group: "Compatibility",
        path: "/{emulator}/titles.json",
        summary: "Every title of an emulator",
        about: "Every title of an emulator, sorted by name: enough to list and search them. Each has the furthest it was shown to get, how its newest run ended, whether it may have broken, and a picture.",
        gives: Gives::Entries,
    },
    Endpoint {
        id: "getTitle",
        group: "Compatibility",
        path: "/{emulator}/titles/{id}.json",
        summary: "Everything about one title",
        about: "One title: what is listed of it, what is known to be wrong with it, its pictures, and its newest runs, each with its build, the machine, who ran it and how it ended.",
        gives: Gives::Detail,
    },
    Endpoint {
        id: "getEverything",
        group: "Compatibility",
        path: "/site.json",
        summary: "Everything at once",
        about: "Every emulator with all of its titles, as `/{emulator}/titles/{id}.json` gives them, in one file. It is large: fetch the others to show a page.",
        gives: Gives::Everything,
    },
];

/// The OpenAPI 3.0 document of the API, served from `server`: its paths from [`ENDPOINTS`], and its
/// schemas from the types that the hub writes, with their comments.
#[cfg(feature = "schema")]
#[must_use]
pub fn openapi(server: &str) -> serde_json::Value {
    use schemars::generate::SchemaSettings;
    use serde_json::{Map, Value, json};
    let mut generator = SchemaSettings::openapi3().into_generator();
    let mut paths = Map::new();
    for e in ENDPOINTS {
        let schema = match e.gives {
            Gives::Status => generator.subschema_for::<Status>(),
            Gives::Summaries => generator.subschema_for::<Vec<Summary>>(),
            Gives::Entries => generator.subschema_for::<Vec<Entry>>(),
            Gives::Detail => generator.subschema_for::<Detail>(),
            Gives::Everything => generator.subschema_for::<Vec<Everything>>(),
        };
        let parameters: Vec<Value> = PARAMETERS
            .iter()
            .filter(|(name, _)| e.path.contains(&format!("{{{name}}}")))
            .map(|(name, about)| {
                json!({"name": name, "in": "path", "required": true, "description": about, "schema": {"type": "string"}})
            })
            .collect();
        let get = json!({
            "operationId": e.id,
            "tags": [e.group],
            "summary": e.summary,
            "description": e.about,
            "parameters": parameters,
            "responses": {"200": {"description": e.summary, "content": {"application/json": {"schema": schema}}}},
        });
        paths.insert(e.path.into(), json!({"get": get}));
    }
    json!({
        "openapi": "3.0.3",
        "info": {
            "title": "emuforge hub API",
            "version": "1",
            "description": "What emuforge's emulators do with games, made from every emulator's compatibility database. Static JSON files: no key, no limits beyond GitHub Pages', and any web page can fetch them.",
        },
        "servers": [{"url": server}],
        "paths": paths,
        "components": {"schemas": generator.take_definitions(true)},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "schema")]
    #[test]
    fn the_openapi_document_has_every_endpoint_and_says_what_each_field_is() {
        let doc = openapi("https://emuforge.org/hub/api/v1");
        let paths = doc["paths"].as_object().unwrap();
        assert_eq!(paths.len(), ENDPOINTS.len());
        let title = &paths["/{emulator}/titles/{id}.json"]["get"];
        assert_eq!(title["parameters"].as_array().unwrap().len(), 2);
        assert_eq!(
            title["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/Detail"
        );
        let schemas = &doc["components"]["schemas"];
        for name in
            ["Status", "Summary", "Entry", "Detail", "Everything", "Run", "Stage", "Outcome"]
        {
            assert!(schemas.get(name).is_some(), "{name}");
        }
        let broke = schemas["Entry"]["properties"]["broke"]["description"].as_str().unwrap();
        assert!(broke.starts_with("Whether something broke"), "{broke}");
        let text = serde_json::to_string(&schemas["Stage"]).unwrap();
        assert!(text.contains("in-game") && text.contains("Its game was reached"), "{text}");
    }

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

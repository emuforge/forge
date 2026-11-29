# forge

What every [emuforge](https://github.com/emuforge) emulator shares: the data
formats and their checks, the parts of a compatibility lab that know nothing
of a console, and the workflows.

## How it fits together

```
a person's lab ── pictures ──> a release of <emulator>-compatibility
       │                                   │
       └── results, pull request ──> <emulator>-compatibility ──> its Pages: the pictures shown now
                                           │
                                          hub ──> one API for every emulator
                                           │
                                  emuforge.github.io ──> the site
```

**No workflow runs a game**: none can have one. People run them, on their own
machines and their own discs. Workflows check what is sent and publish it.

| Repository | What |
|---|---|
| `forge` | this one |
| [`hub`](https://github.com/emuforge/hub) | finds the emulators and makes one API of their databases |
| [`emuforge.github.io`](https://github.com/emuforge/emuforge.github.io) | the site, made from the hub's API |
| `<emulator>` | an emulator, with its lab's adapter and its documentation |
| `<emulator>-compatibility` | its database: `emulator.json`, `titles.json` and `results/` ([`src/data.rs`](src/data.rs)) |

Git holds text. Pictures are in releases, where nothing is lost, and the
newest of each title are on the database's own Pages, which is made again
from nothing each time. A browser cannot fetch a release's files, so the
site only ever reads Pages.

## Adding an emulator

1. Make `<emulator>-compatibility` with an `emulator.json`, a `titles.json`
   (`[]` will do) and the two workflows of
   [xbemu's](https://github.com/emuforge/xbemu-compatibility/tree/main/.github/workflows).
   Set its Pages to GitHub Actions.
2. Write the adapter that runs a title without a window, on this crate.

The hub finds it by its `emulator.json`. Nothing else has to change.

## This crate

`forge check DIR` checks a database and `forge media DIR` lists the pictures
its site shows. It needs no C compiler.

```
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

| Workflow | What |
|---|---|
| `database-check.yml` | checks a database; for pull requests, with no rights |
| `database-media.yml` | publishes the pictures a database shows |

Both are called by the databases' own short workflows.

## Rules

- Everything here knows no console. What does belongs to an adapter.
- Files come from strangers. Every field is bounded, an unknown one is
  refused, and none has room for a path, a user's name or free text.
- A batch is never edited, and published ones stay readable: a change to a
  format takes a new `SCHEMA`, and the old one is still read.
- A result claims no more than its evidence. Whether a title can be played
  is for players to say, not for a lab.
- `data::BLOCKED` names titles that are never run and of which nothing is
  published. It is only for content that is unlawful or harmful to show.
  A title for adults has `"pictures": false` in `titles.json`.
- No game data, savestates or logs, anywhere.
- `unsafe` is not used.

GPL-3.0-or-later (`COPYING`).

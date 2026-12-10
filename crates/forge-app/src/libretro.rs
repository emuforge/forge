//! **What a libretro front end finds of a core:** its library, named `<emulator>_libretro`, and a
//! `.info` file beside it, which says what the core is without loading it. libretro's functions
//! themselves are forge-libretro's, over the core's [`Console`](crate::standalone::Console).
//!
//! `--install-libretro DIR` puts both in a front end's folder of cores. The library is the one
//! beside the program, as it is published (`lib<emulator>_libretro.so` on Linux), and it is
//! copied unchanged.

use std::path::{Path, PathBuf};

use crate::standalone::{Core, Emulator, Opens};

/// What a core's games are, for libretro: the kinds of file, and whether the core needs a path,
/// as it opens a disc itself or the game is too large to read whole. A front end takes a game
/// out of a ZIP itself for a core that reads its games whole.
#[must_use]
pub fn kinds(core: Core) -> (Vec<&'static str>, bool) {
    let mut kinds = core.emulator.files.to_vec();
    let mut push = |ext: &'static str| {
        if !kinds.iter().any(|k| k.eq_ignore_ascii_case(ext)) {
            kinds.push(ext);
        }
    };
    match core.opens {
        Opens::Files => (kinds, false),
        // A disc can be in a ZIP, which forge-disc reads.
        Opens::Discs(_) => {
            for ext in ["cue", "chd", "zip"] {
                push(ext);
            }
            (kinds, true)
        }
        Opens::Paths(_) | Opens::Loaded(_) => (kinds, true),
    }
}

/// The version as libretro shows it: the version, and the commit of a build that knows it.
#[must_use]
pub fn version(emulator: &Emulator) -> String {
    match emulator.commit.filter(|commit| !commit.is_empty()) {
        Some(commit) => format!("{} {}", emulator.version, &commit[..commit.len().min(7)]),
        None => emulator.version.to_owned(),
    }
}

/// The name of a core's library as a libretro front end looks for it, on this platform.
#[must_use]
pub fn library_name(emulator: &Emulator) -> String {
    format!("{}_libretro{}", emulator.name, std::env::consts::DLL_SUFFIX)
}

/// The name that Cargo gives the library of an emulator's libretro crate on this platform: it is
/// beside the program.
#[must_use]
pub fn built_name(emulator: &Emulator) -> String {
    let (prefix, suffix) = (std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    format!("{prefix}{}_libretro{suffix}", emulator.name)
}

/// **A core's `.info` file,** from what it says about itself.
#[must_use]
pub fn info(core: Core) -> String {
    let emulator = core.emulator;
    let (kinds, need_path) = kinds(core);
    let lines = [
        ("display_name", format!("{} (emuforge)", emulator.name)),
        ("authors", "emuforge".into()),
        ("supported_extensions", kinds.join("|")),
        ("corename", emulator.name.into()),
        ("categories", "Emulator".into()),
        ("display_version", version(emulator)),
        ("needs_fullpath", need_path.to_string()),
        ("supports_no_game", "false".into()),
        ("savestate", "true".into()),
        ("savestate_features", "deterministic".into()),
        ("firmware_count", "0".into()),
        (
            "description",
            format!(
                "{name}, an emuforge core. It needs no file of the console's maker. Its saves are \
                 kept in the front end's save folder, in {name}/. Its licence, and who it \
                 credits: https://emuforge.org/emulators/{name}/",
                name = emulator.name
            ),
        ),
    ];
    let mut text = format!(
        "# {}'s core for libretro front ends, from what it says about itself (--install-libretro).\n",
        emulator.name
    );
    for (key, value) in lines {
        text += &format!("{key} = \"{}\"\n", value.replace('"', "'"));
    }
    text
}

/// **Puts the core's library and its `.info` in a front end's folder of cores,** and says what
/// it wrote. `library` is the library to copy: the one beside the program, unless it is given.
///
/// # Errors
/// There is no library, or the files cannot be written.
pub fn install(core: Core, folder: &Path, library: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let emulator = core.emulator;
    let library = match library {
        Some(library) => library.to_owned(),
        None => {
            let program =
                std::env::current_exe().map_err(|e| format!("where is the program? {e}"))?;
            program.with_file_name(built_name(emulator))
        }
    };
    if !library.is_file() {
        return Err(format!(
            "there is no {} beside the program ({}). A core that runs by itself, as xbemu's \
             does, is no libretro core yet. Another one's release packages have it beside the \
             program, and it is built from source with `cargo build -p {}-libretro`",
            built_name(emulator),
            library.display(),
            emulator.name
        ));
    }
    std::fs::create_dir_all(folder)
        .map_err(|e| format!("cannot make {}: {e}", folder.display()))?;
    let into = folder.join(library_name(emulator));
    std::fs::copy(&library, &into).map_err(|e| format!("cannot write {}: {e}", into.display()))?;
    let info = into.with_extension("info");
    crate::files::replace(&info, self::info(core).as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", info.display()))?;
    Ok(vec![into, info])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standalone::{Console, Start};

    fn load(_: &[u8], _: &Start) -> Result<Box<dyn Console>, String> {
        Err("never".into())
    }

    static EMULATOR: Emulator = Emulator {
        name: "testemu",
        version: "1.2.3",
        commit: Some("0123456789abcdef"),
        files: &["tst"],
        buttons: &[],
        own_screen: false,
        settings: &[],
        help: "",
        load,
    };

    #[test]
    fn the_info_says_what_the_core_is() {
        let info = info(Core { emulator: &EMULATOR, opens: Opens::Files });
        for line in [
            "corename = \"testemu\"",
            "supported_extensions = \"tst\"",
            "display_version = \"1.2.3 0123456\"",
            "needs_fullpath = \"false\"",
        ] {
            assert!(info.contains(line), "{line}\n{info}");
        }
    }

    #[test]
    fn the_library_is_copied_unchanged_with_its_info_beside_it() {
        let folder =
            std::env::temp_dir().join(format!("forge-libretro-install-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let library = folder.join("built");
        std::fs::write(&library, b"a library").unwrap();
        let cores = folder.join("cores");
        let core = Core { emulator: &EMULATOR, opens: Opens::Files };
        let written = install(core, &cores, Some(&library)).unwrap();
        assert_eq!(std::fs::read(&written[0]).unwrap(), b"a library");
        assert_eq!(written[0].file_name().unwrap(), library_name(&EMULATOR).as_str());
        assert!(std::fs::read_to_string(&written[1]).unwrap().contains("corename"));
        assert!(install(core, &cores, Some(&folder.join("none"))).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }
}

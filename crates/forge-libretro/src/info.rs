//! **A libretro core's `.info` file:** what it is, without loading it. Lines of `key = "value"`;
//! `#` starts a comment. Writing one for our own cores is forge-app's
//! ([`forge_app::libretro::info`]).

use std::collections::BTreeMap;

/// What a core's `.info` says. Every field can be missing: a core without the file is known by
/// its library's name alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info(BTreeMap<String, String>);

/// A file of the console's maker that a core names (`firmware0_desc` and so on). **It is only
/// said, never asked for:** emuforge does not tell where such a file comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firmware {
    /// What the core calls it.
    pub what: String,
    /// Whether the core can run without it.
    pub optional: bool,
}

impl Info {
    /// Reads a `.info` file's text. A line that is not `key = value` is left out.
    #[must_use]
    pub fn read(text: &str) -> Self {
        let mut fields = BTreeMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
            fields.insert(key.trim().to_owned(), value.to_owned());
        }
        Self(fields)
    }

    /// A field, if it is there and not empty.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// The name that a person reads: `display_name`, or the core's own name.
    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.get("display_name").or_else(|| self.get("corename"))
    }

    /// The kinds of file that it plays, without dots, in lower case.
    #[must_use]
    pub fn extensions(&self) -> Vec<String> {
        self.get("supported_extensions")
            .unwrap_or_default()
            .split('|')
            .map(|kind| kind.trim().trim_start_matches('.').to_lowercase())
            .filter(|kind| !kind.is_empty())
            .collect()
    }

    /// Whether it wants a game's path, and not the game in memory.
    #[must_use]
    pub fn needs_path(&self) -> bool {
        self.get("needs_fullpath").is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }

    /// The files of the console's maker that it names.
    #[must_use]
    pub fn firmware(&self) -> Vec<Firmware> {
        let count: usize = self.get("firmware_count").and_then(|n| n.parse().ok()).unwrap_or(0);
        (0..count.min(64))
            .map(|n| Firmware {
                what: self
                    .get(&format!("firmware{n}_desc"))
                    .or_else(|| self.get(&format!("firmware{n}_path")))
                    .unwrap_or("a file")
                    .to_owned(),
                optional: self
                    .get(&format!("firmware{n}_opt"))
                    .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            })
            .collect()
    }

    /// **Whether it needs a file of the console's maker** to play: one that it names and does
    /// not say is optional.
    #[must_use]
    pub fn needs_maker_files(&self) -> bool {
        self.firmware().iter().any(|firmware| !firmware.optional)
    }

    /// The GPU interface that it needs to draw, if it says one (`required_hw_api`, such as
    /// `OpenGL Core >= 3.3`). The host draws on the CPU only.
    #[must_use]
    pub fn needs_gpu(&self) -> Option<&str> {
        self.get("required_hw_api")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"
# A comment
display_name = "Maker - Console (Core)"
supported_extensions = "nes|.FDS|unf"
needs_fullpath = "false"
firmware_count = 2
firmware0_desc = "disksys.rom (Disk System BIOS)"
firmware0_opt = "true"
firmware1_path = "boot.bin"
required_hw_api = "OpenGL Core >= 3.3"
not a line
"#;

    #[test]
    fn a_core_is_known_by_its_info() {
        let info = Info::read(TEXT);
        assert_eq!(info.display_name(), Some("Maker - Console (Core)"));
        assert_eq!(info.extensions(), ["nes", "fds", "unf"]);
        assert!(!info.needs_path());
        assert_eq!(info.firmware()[0].what, "disksys.rom (Disk System BIOS)");
        assert!(info.firmware()[0].optional);
        assert_eq!(info.firmware()[1], Firmware { what: "boot.bin".into(), optional: false });
        assert!(info.needs_maker_files());
        assert_eq!(info.needs_gpu(), Some("OpenGL Core >= 3.3"));
        assert_eq!(Info::read("").display_name(), None);
        assert!(!Info::read("").needs_maker_files());
    }

    #[test]
    fn our_own_info_is_read_back() {
        use forge_app::standalone::{Console, Core, Emulator, Opens, Start};
        fn load(_: &[u8], _: &Start) -> Result<Box<dyn Console>, String> {
            Err("never".into())
        }
        static EMULATOR: Emulator = Emulator {
            name: "testemu",
            version: "1",
            commit: None,
            files: &["tst", "zz"],
            buttons: &[],
            own_screen: false,
            settings: &[],
            help: "",
            load,
        };
        let text = forge_app::libretro::info(Core { emulator: &EMULATOR, opens: Opens::Files });
        let info = Info::read(&text);
        assert_eq!(info.extensions(), ["tst", "zz"]);
        assert_eq!(info.get("corename"), Some("testemu"));
        assert!(!info.needs_maker_files() && !info.needs_path());
    }
}

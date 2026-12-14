//! End-to-end regression test for dynamically loaded `forge-c` cores that load their own saves
//! through `Start::battery` and `Start::card` without implementing `Console::load_battery`
//! (such as `n64emu`, `lynxemu`, `ngemu`, `ngpemu`, `pcemu`, and `wsemu`).

use std::path::PathBuf;

use forge_app::files::game_id;
use forge_app::screen::Screen;
use forge_app::session::Session;
use forge_app::standalone::{Button, Console, Core, Emulator, Input, Opens, PLAYERS, Start, Waker};

static BUTTONS: [Button; 1] = [Button { name: "a", pad: "south" }];

static EMULATOR: Emulator = Emulator {
    name: "start-battery-test",
    version: "0.1.0",
    commit: None,
    files: &["bin"],
    buttons: &BUTTONS,
    own_screen: false,
    settings: &[],
    help: "",
    load: StartBatteryCore::load,
};

static CORE: Core = Core { emulator: &EMULATOR, opens: Opens::Files };

struct StartBatteryCore {
    game: Vec<u8>,
    battery: Vec<u8>,
    card0: Vec<u8>,
}

impl StartBatteryCore {
    fn load(game: &[u8], start: &Start) -> Result<Box<dyn Console>, String> {
        let battery = match start.battery(game)? {
            Some(bytes) if bytes.len() == 4 && &bytes[..2] == b"SB" => bytes,
            Some(_) => return Err(start.wrong_save("expected 4-byte SB save")),
            None => vec![b'S', b'B', 0, 0],
        };
        let card0 = match start.card(0)? {
            Some(bytes) if bytes.len() == 4 && &bytes[..2] == b"CP" => bytes,
            Some(_) => return Err(start.wrong_card(0, "expected 4-byte CP card")),
            None => vec![b'C', b'P', 0, 0],
        };
        Ok(Box::new(Self { game: game.to_vec(), battery, card0 }))
    }
}

impl Console for StartBatteryCore {
    fn data(&self) -> Vec<u8> {
        self.game.clone()
    }

    fn about(&self) -> (&'static str, String) {
        ("Test", "Start::battery".into())
    }

    fn step(&mut self, _input: &[Input; PLAYERS]) -> Result<(), String> {
        self.battery[2] = self.battery[2].wrapping_add(1);
        self.card0[2] = self.card0[2].wrapping_add(1);
        Ok(())
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        screen.pixels(2, 2).fill(255);
        Ok(())
    }

    fn square(&self) -> f64 {
        4.0 / 3.0
    }

    fn sound(&self) -> &[i16] {
        &[]
    }

    fn sound_rate(&self) -> f64 {
        48_000.0
    }

    fn frame_rate(&self) -> f64 {
        60.0
    }

    fn set(&mut self, _setting: usize, _value: i32) {}

    fn save(&mut self) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(8);
        out.extend_from_slice(&self.battery);
        out.extend_from_slice(&self.card0);
        Ok(out)
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        if state.len() != 8 {
            return Err("bad state".into());
        }
        self.battery.copy_from_slice(&state[..4]);
        self.card0.copy_from_slice(&state[4..8]);
        Ok(())
    }

    fn battery(&self) -> Option<&[u8]> {
        Some(&self.battery)
    }

    // Intentionally do NOT implement `load_battery` (uses default `false`), matching `n64emu`
    // and the other `Start::battery`-based cores.

    fn card(&self, port: usize) -> Option<&[u8]> {
        (port == 0).then_some(self.card0.as_slice())
    }
}

forge_c::export!(CORE);

fn temp_dir(name: &str) -> (PathBuf, PathBuf) {
    let dir =
        std::env::temp_dir().join(format!("forge-c-start-battery-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let game = dir.join("game.bin");
    std::fs::write(&game, b"test-n64-rom").unwrap();
    (dir, game)
}

#[test]
fn start_battery_core_reopens_tracks_cards_power_cycles_and_rejects_corrupt_saves() {
    let (dir, game) = temp_dir("reopen");
    let data_dir = dir.join("data");
    let found = forge_c::host::Found::from_table(forge_c::table!()).unwrap();
    let core = found.core().unwrap();
    let id = game_id(b"test-n64-rom");
    let sav_path = data_dir.join("saves").join(format!("{id}.sav"));
    let card_path = data_dir.join("cards").join("port1.sav");
    let input = [Input::default(); PLAYERS];

    // 1. First launch (no save files yet): step twice and close.
    {
        let mut session = Session::open(core, &game, &data_dir, false, &[], Waker::none()).unwrap();
        assert_eq!(session.paths().save.as_deref(), Some(sav_path.as_path()));
        assert_eq!(session.paths().cards, vec![card_path.clone()]);
        session.step(&input).unwrap();
        session.step(&input).unwrap();
        session.keep_saves();
    }
    assert_eq!(std::fs::read(&sav_path).unwrap(), b"SB\x02\x00");
    assert_eq!(std::fs::read(&card_path).unwrap(), b"CP\x02\x00");

    // 2. Second launch with existing .sav and port1.sav must succeed without calling load_battery.
    {
        let mut session = Session::open(core, &game, &data_dir, false, &[], Waker::none()).unwrap();
        assert_eq!(session.battery(), Some(&b"SB\x02\x00"[..]));
        assert_eq!(session.console_ref().card(0), Some(&b"CP\x02\x00"[..]));
        assert_eq!(session.paths().cards, vec![card_path.clone()]);

        // 3. Save slot 0 at counter=2, step to counter=4, flush, then load slot 0:
        // both battery and card must be backed up as *.before-state-0.sav.
        session.save_slot(0, ((2, 2), &[255; 16])).unwrap();
        session.step(&input).unwrap();
        session.step(&input).unwrap();
        session.keep_saves();
        assert_eq!(std::fs::read(&sav_path).unwrap(), b"SB\x04\x00");
        assert_eq!(std::fs::read(&card_path).unwrap(), b"CP\x04\x00");

        let differed = session.load_slot(0).unwrap();
        assert!(differed);
        assert_eq!(
            std::fs::read(sav_path.with_extension("before-state-0.sav")).unwrap(),
            b"SB\x04\x00"
        );
        assert_eq!(
            std::fs::read(card_path.with_extension("before-state-0.sav")).unwrap(),
            b"CP\x04\x00"
        );
        assert_eq!(session.battery(), Some(&b"SB\x02\x00"[..]));

        // 4. Power cycle preserves in-flight battery and card progress.
        session.step(&input).unwrap();
        session.power_cycle().unwrap();
        assert_eq!(session.battery(), Some(&b"SB\x03\x00"[..]));
        assert_eq!(session.console_ref().card(0), Some(&b"CP\x03\x00"[..]));
    }
    assert_eq!(std::fs::read(&sav_path).unwrap(), b"SB\x03\x00");
    assert_eq!(std::fs::read(&card_path).unwrap(), b"CP\x03\x00");

    // 5. A corrupt save on disk is still rejected with the core's error and left untouched.
    std::fs::write(&sav_path, b"corrupt").unwrap();
    let err =
        Session::open(core, &game, &data_dir, false, &[], Waker::none()).map(|_| ()).unwrap_err();
    assert!(err.contains("expected 4-byte SB save"), "unexpected error: {err}");
    assert_eq!(std::fs::read(&sav_path).unwrap(), b"corrupt");

    let _ = std::fs::remove_dir_all(&dir);
}

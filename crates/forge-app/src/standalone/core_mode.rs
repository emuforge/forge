//! **`--core`: a core for a front end** that launches it. Its channel is standard input and
//! output, with the control messages ([`crate::control`]), and its logs go to standard error.
//!
//! It says `hello` first. Before a game, the front end can ask for the settings and set them,
//! and `load` starts one, in a window of the program's own, with its sound and gamepads. There is
//! no menu, the app's keys do nothing, and no file of settings or controls is read or written:
//! the front end has them. `unload` ends the game, and the program waits for the next `load`.
//! When standard input ends, the game's saves are kept and the program ends.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::WindowId;

use super::args::Options;
use super::pads::Gamepads;
use super::session::describe;
use super::settings::{self, FULLSCREEN};
use super::{App, Core, Devices, MenuBy, Turn, Waker, open};
use crate::control::{self, Code, Error, Event, Server};
use crate::video::Video;

/// Runs `--core` until standard input ends.
pub(super) fn run(core: Core, options: Options) -> Result<u8, String> {
    let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
    let (waker, pending) = Waker::new(events.create_proxy());
    let server = Server::stdio(waker.clone());
    // The player's files in the folders of settings of files, for the front end to choose from
    let data_dir =
        options.data_dir.clone().or_else(|| crate::files::default_data_dir(core.emulator.name));
    let core = match data_dir {
        Some(dir) => Core { emulator: super::find_files(core.emulator, &dir), ..core },
        None => core,
    };
    server.send(&with_event("hello", &hello(core)));
    let emulator = core.emulator;
    let gilrs = (!cfg!(target_os = "ios") && crate::basics::gamepads_allowed())
        .then(|| {
            gilrs::Gilrs::new().map_err(|e| log::warn!(target: "app", "no gamepads: {e}")).ok()
        })
        .flatten();
    let mut host = Host {
        core,
        options,
        server,
        waker: waker.clone(),
        pending,
        values: settings::defaults(emulator),
        pads: Gamepads::new(gilrs),
        playing: None,
        ending: false,
    };
    events.run_app(&mut host).map_err(|e| e.to_string())?;
    host.unload();
    Ok(0)
}

/// What `hello` says in `--core`: the calls of a game, and `load` and `unload`.
fn hello(core: Core) -> Value {
    let mut hello = control::hello(core.emulator);
    if let Some(Value::Array(calls)) = hello.get_mut("calls") {
        calls.extend([json!("load"), json!("unload")]);
    }
    hello
}

/// An answer as an event's message.
fn with_event(name: &str, value: &Value) -> Value {
    let mut all = Map::new();
    all.insert("event".into(), json!(name));
    if let Value::Object(more) = value {
        all.extend(more.clone());
    }
    Value::Object(all)
}

struct Host {
    core: Core,
    /// The command line's options, for each game.
    options: Options,
    server: Server,
    waker: Waker,
    pending: Arc<AtomicBool>,
    /// The settings' values that the front end gave, by their places in the list.
    values: Vec<i32>,
    /// Long-lived gamepad subsystem reused across `load`/`unload` cycles.
    pads: Gamepads,
    playing: Option<App>,
    /// Whether standard input has ended.
    ending: bool,
}

impl Host {
    /// Answers the calls that came.
    fn serve(&mut self, events: &ActiveEventLoop) {
        for (client, line) in self.server.calls() {
            let answer = control::respond(&line, |call| self.call(events, call));
            self.server.answer(client, &answer);
        }
        self.tell();
        if self.server.closed() && !self.ending {
            self.ending = true;
            self.unload();
            events.exit();
        }
    }

    /// Sends what the game says happened.
    fn tell(&mut self) {
        if let Some(app) = &mut self.playing {
            self.server.tell(&std::mem::take(&mut app.events));
        }
    }

    fn call(
        &mut self,
        events: &ActiveEventLoop,
        call: &Map<String, Value>,
    ) -> Result<Value, Error> {
        let name = call.get("call").and_then(Value::as_str).unwrap_or_default();
        match (name, &mut self.playing) {
            ("hello", _) => Ok(hello(self.core)),
            ("load", Some(_)) => Err(Error::new(Code::Failed, "a game runs: unload it first")),
            ("load", None) => {
                let path = call.get("path").and_then(Value::as_str);
                let path = path.ok_or(Error::new(Code::BadRequest, "no \"path\""))?;
                self.load(events, PathBuf::from(path))
            }
            ("unload", _) => {
                self.unload();
                Ok(json!({}))
            }
            (_, Some(app)) => control::answer(app, call),
            ("settings", None) => {
                let all = describe(self.core.emulator, &self.values, true);
                Ok(Value::Array(all.iter().map(control::setting_json).collect()))
            }
            ("set", None) => {
                let id = call.get("setting").and_then(Value::as_str).unwrap_or_default();
                let all = describe(self.core.emulator, &self.values, true);
                let setting = all.iter().find(|s| s.id == id).ok_or_else(|| {
                    Error::new(Code::BadRequest, format!("there is no setting \"{id}\""))
                })?;
                let given = call.get("value").unwrap_or(&Value::Null);
                let value = control::value_of(setting.values, given).ok_or_else(|| {
                    Error::new(Code::BadRequest, format!("\"{id}\" cannot be {given}"))
                })?;
                self.values[setting.index] = value;
                Ok(json!({ "waits": false }))
            }
            _ => Err(Error::new(Code::NoGame, "no game runs: load one first")),
        }
    }

    /// Starts a game in a window of the program's own.
    fn load(&mut self, events: &ActiveEventLoop, path: PathBuf) -> Result<Value, Error> {
        let failed = |why: String| Error::new(Code::Failed, why);
        let mut options = self.options.clone();
        options.game = path;
        let defaults = settings::defaults(self.core.emulator);
        options.settings = (self.values.iter().enumerate())
            .filter(|&(i, value)| defaults.get(i) != Some(value))
            .map(|(i, &value)| (i, value))
            .collect();
        let waker = (self.waker.clone(), self.pending.clone());
        let mut app = open(self.core, options, Devices::AudioOnly, MenuBy::None, Some(waker))
            .map_err(failed)?;
        let title = format!("{} - {}", app.session.name, app.session.emulator.name);
        let fullscreen = app.session.settings.is_on(FULLSCREEN);
        let video = Video::new(events, &title, app.size, fullscreen)
            .map_err(|e| failed(format!("cannot open a window: {e}")))?;
        let pads = std::mem::replace(&mut self.pads, Gamepads::new(None));
        app.take_gamepads(pads);
        app.take_window(video);
        app.listened = true;
        let (title, id) = (app.session.name.clone(), app.session.id.clone());
        app.events.push(Event::GameStarted { title: title.clone(), id: id.clone() });
        self.playing = Some(app);
        Ok(json!({ "title": title, "id": id }))
    }

    /// Ends the game, if one runs: its saves are kept, and its window closes.
    fn unload(&mut self) {
        let Some(mut app) = self.playing.take() else { return };
        // What the front end set while it ran is used for the next game.
        let own = app.session.settings.0.clone();
        self.values = own;
        self.server.tell(&std::mem::take(&mut app.events));
        let (video, pads, stopped) = app.give_back();
        self.pads = pads;
        drop(video);
        if let Some(why) = stopped {
            log::info!(target: "core", "the game had stopped: {why}");
        }
        self.server.tell(&[Event::GameEnded]);
    }
}

impl ApplicationHandler for Host {
    fn user_event(&mut self, events: &ActiveEventLoop, (): ()) {
        match &mut self.playing {
            Some(app) => app.woke(),
            None => self.pending.store(false, Ordering::Release),
        }
        self.serve(events);
    }

    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let Some(app) = &mut self.playing
            && !app.on_window(event)
        {
            // The window's close button ends the game, and the program waits for another.
            self.unload();
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        self.serve(events);
        let Some(app) = &mut self.playing else {
            events.set_control_flow(ControlFlow::Wait);
            return;
        };
        match app.turn() {
            Turn::End => {
                self.unload();
                events.set_control_flow(ControlFlow::Wait);
            }
            Turn::Until(next) => {
                self.tell();
                events.set_control_flow(ControlFlow::WaitUntil(next));
            }
            Turn::NoWindow => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{EMULATOR, HANDHELD};
    use super::super::{Emulator, Opens};
    use super::*;

    #[test]
    fn rumble_is_described_before_a_game_as_it_may_be_there() {
        let all = describe(&EMULATOR, &settings::defaults(&EMULATOR), true);
        assert!(all.iter().any(|s| s.id == "rumble"));
        assert_eq!(all.len(), settings::all(EMULATOR.settings).count());
    }

    #[test]
    fn hello_says_that_the_aspect_is_console_at_first_only_for_a_console_with_a_screen_of_its_own()
    {
        let aspect = |emulator: &'static Emulator| {
            let hello = hello(Core { emulator, opens: Opens::Files });
            let settings = hello["settings"].as_array().unwrap().clone();
            let aspect = settings.into_iter().find(|s| s["id"] == "aspect").unwrap();
            (aspect["default"].clone(), aspect["value"].clone())
        };
        assert_eq!(aspect(&HANDHELD), (json!("Console"), json!("Console")));
        assert_eq!(aspect(&EMULATOR), (json!("4:3"), json!("4:3")));
    }
}

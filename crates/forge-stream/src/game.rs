//! **The game socket**: what a player sends the game that runs on the server, and what it hears
//! back. Each message is one JSON text, tagged by `type`.
//!
//! A host serves it beside the stream's own socket: buttons, the mouse, keys and the menu's
//! calls go this way, and the picture and sound come back on the stream. The session reads
//! [`ToGame`] and writes [`FromGame`], and every player writes and reads the same types, so the
//! two ends cannot drift apart.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The most players that a game has.
pub const PLAYERS: usize = 4;
/// The axes of a controller: the two sticks.
pub const AXES: usize = 4;

/// What a player sends the game.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToGame {
    /// What a player's controller holds.
    Input {
        /// The player, from 0. In a room it is this device's own controller, which the room
        /// moves to the seat it has.
        #[serde(default)]
        player: usize,
        /// The buttons, by their places in the core's list.
        #[serde(default)]
        buttons: u32,
        /// The sticks.
        #[serde(default)]
        axes: [i16; AXES],
        /// How far the analog buttons are pressed, from 0 to 255.
        #[serde(default)]
        pressure: Vec<u8>,
    },
    /// The mouse, or a finger on the picture.
    Pointer {
        /// Where, in the game's dots.
        x: i32,
        /// Where, in the game's dots.
        y: i32,
        /// The left button.
        #[serde(default)]
        left: bool,
        /// The right button.
        #[serde(default)]
        right: bool,
        /// Whether it is on the picture at all.
        #[serde(default)]
        on_screen: bool,
    },
    /// The keys of a keyboard that the console has, held: the first 64 and the next 64.
    Keys {
        /// Keys 0 to 63.
        lo: u64,
        /// Keys 64 to 127.
        hi: u64,
    },
    /// Which players have a controller plugged in.
    Plug {
        /// For each player.
        players: [bool; PLAYERS],
    },
    /// A call of the app's control interface, answered by [`FromGame::ControlReply`].
    Control {
        /// What the answer is matched by.
        id: Value,
        /// The call.
        call: Value,
    },
    /// The stream scaling setting (`Auto`, `Off`, `2x` ... `4x`).
    Scale {
        /// Its choice.
        value: String,
    },
    /// The game's rectangle on the player's screen in device pixels, and its device pixel ratio.
    View {
        /// Width, in device pixels.
        width: u32,
        /// Height, in device pixels.
        height: u32,
        /// Device pixels for each pixel of the page.
        #[serde(default = "one")]
        pixel_ratio: f64,
    },
    /// The bitrate setting (`Auto`, or `<n> Mbps`).
    Bitrate {
        /// Its choice.
        value: String,
    },
    /// One of the stream's own settings, by its id in the menu (`stream_encoder`,
    /// `stream_fullcolor`, `stream_rate_control`, `stream_crf`, `stream_paint_over`, `stream_turbo`,
    /// `stream_use_cpu`, `stream_cpu_threads`): the stream starts again with it.
    Stream {
        /// The setting's id.
        id: String,
        /// Its value, as the menu shows it.
        value: String,
    },
    /// Whether this player wants the stream's figures ([`FromGame::Stats`]), once a second.
    Stats {
        /// On or off.
        on: bool,
    },
    /// Asks for a [`FromGame::Pong`] with the same time, for the round trip.
    Ping {
        /// The player's clock, in milliseconds.
        at: f64,
    },
    /// The game ends.
    Quit,
}

fn one() -> f64 {
    1.0
}

impl ToGame {
    /// What a controller holds, with the pressure of its analog buttons: the first eight buttons
    /// are fully pressed or not at all, and the triggers (`[left, right]`, from 0 to 1) go into
    /// places 6 and 7 where they are pressed at all, as an Xbox pad's are.
    #[must_use]
    pub fn input(player: usize, buttons: u32, axes: [i16; AXES], triggers: [f32; 2]) -> Self {
        let full = |bit: u32| if buttons & (1 << bit) != 0 { 255 } else { 0 };
        let trigger = |at: usize, bit: u32| {
            let byte = (triggers[at].clamp(0.0, 1.0) * 255.0).round() as u8;
            if byte > 0 { byte } else { full(bit) }
        };
        let pressure = vec![
            full(0),
            full(1),
            full(2),
            full(3),
            full(4),
            full(5),
            trigger(0, 6),
            trigger(1, 7),
        ];
        Self::Input { player, buttons, axes, pressure }
    }

    /// The message as it is sent.
    #[must_use]
    pub fn to_text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// The picture's size and shape, as the game and the stream have them now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    /// The stream's width.
    #[serde(default)]
    pub width: u32,
    /// The stream's height.
    #[serde(default)]
    pub height: u32,
    /// The game's own width, before the stream scaled it.
    #[serde(default)]
    pub base_width: u32,
    /// The game's own height.
    #[serde(default)]
    pub base_height: u32,
    /// The picture's width for its height, as the emulator shows it by default.
    #[serde(default)]
    pub shape: f64,
    /// The same when the picture's dots are square, for the player's own choice of an aspect.
    #[serde(default)]
    pub square: f64,
    /// The one that the game itself asks for, such as that of a monitor that stands upright.
    #[serde(default)]
    pub preferred: Option<f64>,
    /// The controller that the game reads now, which the controls on a touch screen follow.
    #[serde(default)]
    pub controller: Option<String>,
    /// Whether frames reach the encoder without a copy.
    #[serde(default)]
    pub zero_copy: bool,
    /// The encoder.
    #[serde(default)]
    pub encoder: String,
    /// The bitrate, in kbit/s.
    #[serde(default)]
    pub kbps: u32,
    /// What the stream runs at, in words for a menu.
    #[serde(default)]
    pub note: String,
}

/// What the game tells a player.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromGame {
    /// First, once: what the core is (its `hello`), what the game is (`info`), and the shape.
    Hello {
        /// The core's `hello`.
        #[serde(default)]
        hello: Value,
        /// The game's `info`.
        #[serde(default)]
        info: Value,
        /// The shape.
        #[serde(flatten)]
        shape: Shape,
        /// Whether the encoder runs on the GPU.
        #[serde(default)]
        hardware: bool,
    },
    /// The shape changed.
    Shape(Shape),
    /// How strongly a player's controller rumbles.
    Rumble {
        /// The player.
        player: usize,
        /// The strong motor, from 0 to 1.
        low: f32,
        /// The weak motor, from 0 to 1.
        high: f32,
    },
    /// The answer to a [`ToGame::Control`].
    ControlReply {
        /// The call's `id`.
        id: Value,
        /// What it answered.
        reply: Value,
    },
    /// The answer to a [`ToGame::Ping`].
    Pong {
        /// The time the ping had.
        at: f64,
    },
    /// What the stream and its server did in the last second, for a player that asked.
    Stats(Stats),
    /// The game ended.
    Ended {
        /// Why, in words for the player.
        reason: String,
    },
}

/// What the stream and its server did in the last second.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Frames the game ran, a second: under the console's own rate, the game fell behind.
    #[serde(default)]
    pub game_fps: f64,
    /// Frames encoded.
    pub encoded_fps: f64,
    /// What they came to, in megabits a second.
    pub video_mbps: f64,
    /// The server's processors, in percent.
    pub cpu_percent: f64,
    /// Its GPU, in percent, where it says.
    #[serde(default)]
    pub gpu_percent: Option<f64>,
    /// Its memory, used and in all, in bytes.
    pub mem_used: u64,
    /// Its memory in all.
    pub mem_total: u64,
}

impl FromGame {
    /// Reads a message; `None` for one of a kind this side does not know.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    /// The message as it is sent.
    #[must_use]
    pub fn to_text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn input_reads_as_the_session_always_read_it() {
        let text = r#"{"type":"input","player":1,"buttons":5,"axes":[1,2,3,4],"pressure":[255]}"#;
        let ToGame::Input { player, buttons, axes, pressure } = serde_json::from_str(text).unwrap()
        else {
            panic!("an input");
        };
        assert_eq!((player, buttons, axes, pressure), (1, 5, [1, 2, 3, 4], vec![255]));
        let bare: ToGame = serde_json::from_str(r#"{"type":"input"}"#).unwrap();
        assert!(matches!(bare, ToGame::Input { player: 0, buttons: 0, .. }));
    }

    #[test]
    fn a_trigger_pressed_part_way_says_how_far() {
        let ToGame::Input { pressure, .. } = ToGame::input(0, 0b1000_0001, [0; AXES], [0.5, 0.0])
        else {
            panic!("an input");
        };
        assert_eq!(pressure, [255, 0, 0, 0, 0, 0, 128, 255]);
    }

    #[test]
    fn a_view_without_a_ratio_is_one_pixel_for_one() {
        let view: ToGame =
            serde_json::from_str(r#"{"type":"view","width":800,"height":600}"#).unwrap();
        assert_eq!(view, ToGame::View { width: 800, height: 600, pixel_ratio: 1.0 });
        assert_eq!(ToGame::Quit.to_text(), r#"{"type":"quit"}"#);
    }

    #[test]
    fn hello_carries_the_shape_beside_the_core() {
        let text = json!({
            "type": "hello", "hello": {"emulator": {"name": "mdemu"}}, "info": {"frame_rate": 60},
            "width": 1280, "height": 896, "base_width": 320, "base_height": 224, "shape": 1.25,
            "encoder": "VAAPI", "hardware": true, "zero_copy": true, "kbps": 7000, "note": "",
        });
        let Some(FromGame::Hello { hello, shape, hardware, .. }) =
            FromGame::parse(&text.to_string())
        else {
            panic!("a hello");
        };
        assert_eq!(hello["emulator"]["name"], "mdemu");
        assert_eq!((shape.width, shape.base_width, shape.kbps), (1280, 320, 7000));
        assert!(hardware);
        let rumble = FromGame::parse(r#"{"type":"rumble","player":1,"low":0.5,"high":0}"#);
        assert_eq!(rumble, Some(FromGame::Rumble { player: 1, low: 0.5, high: 0.0 }));
        assert_eq!(FromGame::parse(r#"{"type":"later"}"#), None);
    }
}

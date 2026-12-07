//! **What a person's session did** (`--play-record FILE`), for a lab to report it: the build, what
//! identifies the game, how long it ran, when its first picture came, for how many frames the
//! player held something, and why it stopped, if it did. It names no file and has no picture.
//! The person says how far they got. This is what backs it up.

use std::path::Path;

use serde_json::json;

use super::{AXES, Input};

/// What is counted while the game runs.
#[derive(Debug, Default)]
pub(crate) struct Played {
    /// When the first picture of more than one colour was seen, in the console's seconds.
    pub first_picture: Option<f64>,
    /// For how many frames the player held a button, or moved a stick.
    pub held: u64,
}

impl Played {
    /// Counts a frame of what the players held.
    pub fn frame(&mut self, seen: &[Input]) {
        if seen.iter().any(|input| input.buttons != 0 || input.axes != [0; AXES]) {
            self.held += 1;
        }
    }

    /// Whether the picture is still to be looked at, on this frame: about once a second.
    pub fn looks(&self, frames: u64, rate: f64) -> bool {
        self.first_picture.is_none() && frames.is_multiple_of(rate.round().max(1.0) as u64)
    }

    /// Looks at a picture of four bytes for each dot. Only one of more than one colour counts.
    pub fn picture(&mut self, rgba: &[u8], seconds: f64) {
        let mut dots = rgba.as_chunks::<4>().0.iter().map(|dot| &dot[..3]);
        if let Some(first) = dots.next()
            && dots.any(|dot| dot != first)
        {
            self.first_picture = Some(seconds);
        }
    }

    /// Writes the record. `seconds` is how long the console ran, in its own seconds.
    pub fn write(
        &self,
        path: &Path,
        version: &str,
        game: &str,
        seconds: f64,
        stopped: Option<&str>,
    ) -> Result<(), String> {
        let record = json!({
            "version": version,
            "game": game,
            "seconds": seconds,
            "first_picture": self.first_picture,
            "held": self.held,
            "stopped": stopped,
        });
        let text = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
        std::fs::write(path, text + "\n").map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_picture_of_more_than_one_colour_is_one() {
        let mut played = Played::default();
        played.picture(&[0, 0, 0, 255].repeat(16), 1.0);
        assert_eq!(played.first_picture, None);
        let mut two = [9, 9, 9, 255].repeat(16);
        two[4 * 7] = 200;
        played.picture(&two, 2.0);
        assert_eq!(played.first_picture, Some(2.0));
        assert!(!played.looks(120, 60.0), "it is looked at until one is found");
    }

    #[test]
    fn a_frame_counts_when_anybody_holds_anything() {
        let mut played = Played::default();
        let mut seen = [Input::default(); 2];
        played.frame(&seen);
        seen[1].axes[0] = -300;
        played.frame(&seen);
        seen[1] = Input::default();
        seen[0].buttons = 1 << 4;
        played.frame(&seen);
        assert_eq!(played.held, 2);
    }

    #[test]
    fn the_picture_is_looked_at_about_once_a_second() {
        let played = Played::default();
        assert!(played.looks(60, 59.94) && !played.looks(61, 59.94) && played.looks(1, 0.0));
    }

    #[test]
    fn the_record_names_no_file() {
        let dir = std::env::temp_dir().join(format!("played-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("record.json");
        let played = Played { first_picture: Some(0.5), held: 7 };
        played.write(&path, "x 1.0 (abc1234)", &"a".repeat(40), 12.0, None).unwrap();
        let read: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(read["held"], 7);
        assert_eq!(read["stopped"], serde_json::Value::Null);
        assert_eq!(read.as_object().unwrap().len(), 6);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

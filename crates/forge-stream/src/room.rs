//! **A room**: the people around one game that runs on a server, apart from how the game reaches
//! them. Each message is one JSON text on the room's own socket, tagged by `type`.
//!
//! A room has a host, who started it and whose saves the game uses, players in seats, and
//! viewers who watch and chat. It has two links: one to play ([`Role::Player`]) and one to watch
//! ([`Role::Viewer`]), so that a host hands each to whom it is for. The seats are the game's
//! controller ports: a seat is held by one person, and a person can hold several (two pads on
//! one device). A device's own controllers go to the seats its person holds, in order
//! ([`RoomState::port_of`]).
//!
//! The room outlives its games: the host changes the game ([`ToRoom::ChangeGame`]), and the
//! seats, the people and the chat stay. Each game is a new [`Game::generation`], at which the
//! players open the game again. Nothing here says how the game reaches them: today it is a
//! stream from the server, and a room of players who each run the game themselves would be the
//! same room.

use serde::{Deserialize, Serialize};

use crate::game::PLAYERS;

/// Who someone in a room is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The one who started it: changes the game, moves people, and ends it.
    Host,
    /// Someone who came by the link to play: takes a seat, and plays in it.
    Player,
    /// Someone who came by the link to watch: watches and chats.
    Viewer,
}

/// Someone in a room.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// Theirs while they are in it.
    pub id: u32,
    /// Their name.
    pub name: String,
    /// Who they are in it.
    pub role: Role,
    /// What they came with: `app` or `web`.
    #[serde(default)]
    pub client: String,
    /// The encoders their decoder takes ([`crate::caps`]), once they said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plays: Option<Vec<String>>,
    /// The format that the stream has now and that gives them no picture
    /// ([`crate::caps::format_named`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck: Option<String>,
    /// Whether this member's camera is currently on.
    #[serde(default)]
    pub camera: bool,
    /// Whether this member's microphone is currently on.
    #[serde(default)]
    pub mic: bool,
    /// The stream transport this member is currently using (`webtransport` or `websockets`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
}

/// The game a room plays now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Game {
    /// Its id on the server.
    pub id: String,
    /// Its name.
    pub title: String,
    /// Its system's folder name, such as `md`.
    pub system: String,
    /// Counts the games of the room: a new one means that the players open the game again.
    pub generation: u32,
}

/// The two links of a room, which only its host is given.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Links {
    /// To play.
    pub play: String,
    /// To watch and chat.
    pub watch: String,
}

/// A room as it is now: sent whole to everyone in it at each change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomState {
    /// The room's id.
    pub id: String,
    /// The game.
    pub game: Game,
    /// Who holds each seat.
    pub seats: [Option<u32>; PLAYERS],
    /// Everyone in it, the host first.
    pub members: Vec<Member>,
    /// Whether a game is being started in place of the last.
    #[serde(default)]
    pub changing: Option<String>,
    /// Whether it was started for co-op, and every profile of the server sees it.
    #[serde(default)]
    pub listed: bool,
    /// The host's theme, as a front end's settings have it (its lines): the room looks the same
    /// to everyone in it, guests who came by a link with no theme of their own above all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// The encoder the game's stream is in, by the name the stream's settings give it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// Whom the host named the room's speaker: their tile is marked for everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<u32>,
    /// Whether this server currently offers WebTransport (UDP) streaming.
    #[serde(default)]
    pub webtransport: bool,
}

impl RoomState {
    /// **Whether a member fell back to WebSockets while the server offers WebTransport**: the
    /// stream still plays, and the room notes it on their tile so the host knows they are on TCP.
    #[must_use]
    pub fn fell_back_to_ws(&self, id: u32) -> bool {
        if !self.webtransport {
            return false;
        }
        self.member(id).is_some_and(|m| m.transport.as_deref() == Some("websockets"))
    }
    /// **The stream's format, where someone's decoder does not take it**: they see no picture until
    /// the host chooses another. It is what they said of this stream, or else its encoder, which
    /// they said they do not decode. Nothing is changed for them.
    #[must_use]
    pub fn cannot_play(&self, id: u32) -> Option<&str> {
        let member = self.member(id)?;
        if member.stuck.is_some() {
            return member.stuck.as_deref();
        }
        let encoder = self.encoder.as_deref()?;
        let plays = member.plays.as_ref()?;
        (!plays.iter().any(|p| p == encoder)).then_some(encoder)
    }

    /// Someone in it, by id.
    #[must_use]
    pub fn member(&self, id: u32) -> Option<&Member> {
        self.members.iter().find(|m| m.id == id)
    }

    /// The seats someone holds, in order.
    #[must_use]
    pub fn seats_of(&self, id: u32) -> Vec<usize> {
        (0..PLAYERS).filter(|&seat| self.seats[seat] == Some(id)).collect()
    }

    /// The game's controller port that a device's own controller `local` drives for someone:
    /// the `local`-th seat they hold.
    #[must_use]
    pub fn port_of(&self, id: u32, local: usize) -> Option<usize> {
        self.seats_of(id).get(local).copied()
    }

    /// The first seat no one holds.
    #[must_use]
    pub fn free_seat(&self) -> Option<usize> {
        self.seats.iter().position(Option::is_none)
    }

    /// Which ports have someone in them.
    #[must_use]
    pub fn plugged(&self) -> [bool; PLAYERS] {
        self.seats.map(|seat| seat.is_some())
    }
}

/// A line of the room's chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// Its number in the room, which a reply names.
    #[serde(default)]
    pub id: u64,
    /// When it was said, in milliseconds since 1970.
    #[serde(default)]
    pub at: u64,
    /// Who said it.
    pub from: u32,
    /// Their name, as it was then.
    pub name: String,
    /// What they said.
    pub text: String,
    /// The line it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
}

/// Someone on the server asking the host to let them into a room.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Knock {
    /// Their request's id while it is pending.
    pub id: String,
    /// Their name.
    pub name: String,
    /// Whether they asked to play or to watch.
    pub wants: Role,
    /// When they asked, in milliseconds since 1970.
    #[serde(default)]
    pub since: u64,
}

/// The longest line of chat, in bytes.
pub const MAX_LINE: usize = 500;

/// What the room tells someone in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromRoom {
    /// Sent to someone waiting for the host to approve their request to join.
    Waiting {
        /// What is shown while they wait.
        text: String,
    },
    /// First, once: who they are, and the room.
    Welcome {
        /// Their id.
        you: u32,
        /// Their own secret for the room's other sockets (the stream's and the game's), which say
        /// who they are with it.
        ticket: String,
        /// The room.
        room: RoomState,
        /// Its links, for its host only.
        #[serde(default)]
        links: Option<Links>,
        /// The chat so far, oldest first.
        #[serde(default)]
        chat: Vec<Line>,
    },
    /// The room changed.
    State {
        /// The room.
        room: RoomState,
    },
    /// Someone said something.
    Chat(Line),
    /// Something the room says, in words for everyone: who came, who left, a game that did not start.
    Notice {
        /// What it says.
        text: String,
    },
    /// The pending join requests, sent to the host on change and on welcome.
    Knocks {
        /// Everyone currently waiting for approval, oldest first.
        knocks: Vec<Knock>,
    },
    /// The room's links are new ones, sent to its host: the last ones let no one in any more.
    Links {
        /// The new ones.
        links: Links,
    },
    /// The room ended, or let someone in no longer.
    Ended {
        /// Why, in words for everyone.
        reason: String,
    },
}

impl FromRoom {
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

/// What someone in a room asks of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToRoom {
    /// Says something in the chat.
    Chat {
        /// What.
        text: String,
        /// The line it answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<u64>,
    },
    /// Changes their own name.
    Name {
        /// The new one.
        name: String,
    },
    /// A player takes a seat no one holds, or leaves theirs (`None`), and watches.
    Sit {
        /// Which.
        seat: Option<usize>,
    },
    /// The host puts someone in a seat, or takes them out of theirs (`None`).
    Seat {
        /// Who.
        member: u32,
        /// Which.
        seat: Option<usize>,
    },
    /// The host says what the room looks like: its theme's lines.
    Theme {
        /// Its lines.
        lines: String,
    },
    /// The host frees a seat, whoever holds it.
    Release {
        /// Which.
        seat: usize,
    },
    /// The host names the room's speaker, or no one (`None`).
    Speaker {
        /// Who.
        #[serde(default)]
        member: Option<u32>,
    },
    /// The host sends someone away.
    Kick {
        /// Who.
        member: u32,
    },
    /// Says which encoders their decoder takes ([`crate::caps::Decodes::encoders`]).
    Decodes {
        /// Their names, as the stream's settings give them.
        plays: Vec<String>,
        /// The format of the stream, while it gives them no picture ([`Member::stuck`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stuck: Option<String>,
    },
    /// The host starts another game in the room.
    ChangeGame {
        /// Its id on the server.
        game_id: String,
    },
    /// The host answers a pending join request: `Some(role)` admits them, `None` denies them.
    Admit {
        /// The request's id.
        knock: String,
        /// The role they are admitted as, or `None` to deny.
        #[serde(default)]
        role: Option<Role>,
    },
    /// Updates this member's camera and microphone on/off state.
    Media {
        /// Whether the camera is on.
        camera: bool,
        /// Whether the microphone is on.
        mic: bool,
    },
    /// Reports which media transport this member is currently using (`webtransport` or `websockets`).
    Transport {
        /// Transport identifier (`"webtransport"` or `"websockets"`).
        transport: String,
    },
    /// The host ends the room.
    End,
}

impl ToRoom {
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

    /// Whether only the host may ask it.
    #[must_use]
    pub fn host_only(&self) -> bool {
        matches!(
            self,
            Self::Seat { .. }
                | Self::Release { .. }
                | Self::Theme { .. }
                | Self::Speaker { .. }
                | Self::Kick { .. }
                | Self::ChangeGame { .. }
                | Self::Admit { .. }
                | Self::End
        )
    }
}

/// Binary media frame kind: H.264 Annex-B video frame (`flags & 1` = key frame).
pub const MEDIA_VIDEO: u8 = 0x01;
/// Binary media frame kind: Opus audio packet.
pub const MEDIA_AUDIO_OPUS: u8 = 0x02;
/// Binary media frame kind: video decoder configuration / SPS+PPS.
pub const MEDIA_VIDEO_CONFIG: u8 = 0x03;
/// Maximum size in bytes of a client-sent binary media frame.
pub const MEDIA_FRAME_MAX: usize = 256 * 1024;

/// Encodes a client-to-server binary media frame: `[kind, flags, payload...]`.
/// Returns `None` if `kind` is unknown or the frame exceeds [`MEDIA_FRAME_MAX`].
#[must_use]
pub fn encode_client_frame(kind: u8, flags: u8, payload: &[u8]) -> Option<Vec<u8>> {
    if !matches!(kind, MEDIA_VIDEO | MEDIA_AUDIO_OPUS | MEDIA_VIDEO_CONFIG) {
        return None;
    }
    if 2 + payload.len() > MEDIA_FRAME_MAX {
        return None;
    }
    let mut out = Vec::with_capacity(2 + payload.len());
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(payload);
    Some(out)
}

/// Validates and splits a client-to-server binary media frame into `(kind, flags, payload)`.
#[must_use]
pub fn decode_client_frame(bytes: &[u8]) -> Option<(u8, u8, &[u8])> {
    if bytes.len() < 2 || bytes.len() > MEDIA_FRAME_MAX {
        return None;
    }
    let kind = bytes[0];
    if !matches!(kind, MEDIA_VIDEO | MEDIA_AUDIO_OPUS | MEDIA_VIDEO_CONFIG) {
        return None;
    }
    Some((kind, bytes[1], &bytes[2..]))
}

/// Prefixes a validated client binary frame with the server-assigned sender member id (`u32` BE).
#[must_use]
pub fn prefix_sender(sender: u32, frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + frame.len());
    out.extend_from_slice(&sender.to_be_bytes());
    out.extend_from_slice(frame);
    out
}

/// Splits a server-to-client binary media frame into `(sender, kind, flags, payload)`.
#[must_use]
pub fn decode_server_frame(bytes: &[u8]) -> Option<(u32, u8, u8, &[u8])> {
    if bytes.len() < 6 {
        return None;
    }
    let sender = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let (kind, flags, payload) = decode_client_frame(&bytes[4..])?;
    Some((sender, kind, flags, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> RoomState {
        let member = |id, role| Member {
            id,
            name: format!("m{id}"),
            role,
            client: "web".into(),
            plays: None,
            stuck: None,
            camera: false,
            mic: false,
            transport: None,
        };
        RoomState {
            id: "r".into(),
            game: Game { id: "g".into(), title: "Game".into(), system: "md".into(), generation: 1 },
            seats: [Some(1), Some(2), Some(1), None],
            members: vec![member(1, Role::Host), member(2, Role::Player), member(3, Role::Viewer)],
            changing: None,
            listed: false,
            theme: None,
            encoder: None,
            speaker: None,
            webtransport: false,
        }
    }

    #[test]
    fn ws_fallback_is_reported_only_when_server_offers_webtransport() {
        let mut room = room();
        room.members[1].transport = Some("websockets".into());
        room.members[2].transport = Some("webtransport".into());
        assert!(!room.fell_back_to_ws(2), "server does not offer WebTransport");
        room.webtransport = true;
        assert!(room.fell_back_to_ws(2), "member fell back to WebSockets");
        assert!(!room.fell_back_to_ws(3), "member is on WebTransport");
        assert!(!room.fell_back_to_ws(1), "member has not reported yet");
        let parsed = ToRoom::parse(r#"{"type":"transport","transport":"websockets"}"#);
        assert_eq!(parsed, Some(ToRoom::Transport { transport: "websockets".into() }));
        assert!(!parsed.unwrap().host_only());
    }

    #[test]
    fn a_devices_controllers_go_to_its_persons_seats_in_order() {
        let room = room();
        assert_eq!(room.seats_of(1), [0, 2]);
        assert_eq!(room.port_of(1, 1), Some(2));
        assert_eq!(room.port_of(2, 0), Some(1));
        assert_eq!(room.port_of(2, 1), None);
        assert_eq!(room.port_of(3, 0), None, "a viewer drives nothing");
        assert_eq!(room.free_seat(), Some(3));
        assert_eq!(room.plugged(), [true, true, true, false]);
    }

    #[test]
    fn someone_whose_decoder_does_not_take_the_stream_is_said_to() {
        let mut room = room();
        assert_eq!(room.cannot_play(2), None, "no encoder said");
        room.encoder = Some("H.265".into());
        assert_eq!(room.cannot_play(2), None, "they said nothing");
        room.members[1].plays = Some(vec!["H.264".into(), "VP9".into()]);
        room.members[2].plays = Some(vec!["H.264".into(), "H.265".into()]);
        assert_eq!(room.cannot_play(2), Some("H.265"));
        assert_eq!(room.cannot_play(3), None);
        assert_eq!(
            ToRoom::parse(r#"{"type":"decodes","plays":["H.264"]}"#),
            Some(ToRoom::Decodes { plays: vec!["H.264".into()], stuck: None })
        );
        // Their decoder takes H.265, but not all of it.
        room.members[2].stuck = Some("H.265 full color".into());
        assert_eq!(room.cannot_play(3), Some("H.265 full color"));
    }

    #[test]
    fn messages_read_back_as_they_were_written() {
        let welcome = FromRoom::Welcome {
            you: 2,
            ticket: "t".into(),
            room: room(),
            links: None,
            chat: Vec::new(),
        };
        assert_eq!(FromRoom::parse(&welcome.to_text()), Some(welcome));
        let line = FromRoom::Chat(Line {
            id: 1,
            at: 0,
            from: 3,
            name: "m3".into(),
            text: "hi".into(),
            reply_to: None,
        });
        assert!(line.to_text().contains(r#""type":"chat""#));
        assert_eq!(FromRoom::parse(&line.to_text()), Some(line));
        let sit = ToRoom::parse(r#"{"type":"sit","seat":2}"#);
        assert_eq!(sit, Some(ToRoom::Sit { seat: Some(2) }));
        assert!(!sit.unwrap().host_only());
        assert!(ToRoom::ChangeGame { game_id: "x".into() }.host_only());
        let waiting = FromRoom::Waiting { text: "Waiting for host".into() };
        assert_eq!(FromRoom::parse(&waiting.to_text()), Some(waiting));
        let knocks = FromRoom::Knocks {
            knocks: vec![Knock {
                id: "k1".into(),
                name: "Alex".into(),
                wants: Role::Player,
                since: 1234,
            }],
        };
        assert!(knocks.to_text().contains(r#""type":"knocks""#));
        assert_eq!(FromRoom::parse(&knocks.to_text()), Some(knocks));
        let admit = ToRoom::Admit { knock: "k1".into(), role: Some(Role::Viewer) };
        assert!(admit.host_only());
        assert_eq!(ToRoom::parse(&admit.to_text()), Some(admit));
        let deny = ToRoom::parse(r#"{"type":"admit","knock":"k1"}"#);
        assert_eq!(deny, Some(ToRoom::Admit { knock: "k1".into(), role: None }));
        assert!(deny.unwrap().host_only());
        let media = ToRoom::parse(r#"{"type":"media","camera":true,"mic":false}"#);
        assert_eq!(media, Some(ToRoom::Media { camera: true, mic: false }));
        assert!(!media.unwrap().host_only());
        let speaker = ToRoom::parse(r#"{"type":"speaker","member":2}"#);
        assert_eq!(speaker, Some(ToRoom::Speaker { member: Some(2) }));
        assert!(speaker.unwrap().host_only());
        assert_eq!(ToRoom::parse(r#"{"type":"speaker"}"#), Some(ToRoom::Speaker { member: None }));
    }

    #[test]
    fn member_media_flags_default_to_false() {
        let m: Member =
            serde_json::from_str(r#"{"id":1,"name":"a","role":"player"}"#).expect("valid member");
        assert!(!m.camera);
        assert!(!m.mic);
    }

    #[test]
    fn binary_media_frames_roundtrip_and_cap_size() {
        let payload = [1u8, 2, 3, 4];
        let client = encode_client_frame(MEDIA_VIDEO, 1, &payload).expect("valid frame");
        assert_eq!(decode_client_frame(&client), Some((MEDIA_VIDEO, 1, payload.as_slice())));
        let server = prefix_sender(42, &client);
        assert_eq!(decode_server_frame(&server), Some((42, MEDIA_VIDEO, 1, payload.as_slice())));

        assert_eq!(encode_client_frame(0x99, 0, &payload), None, "unknown kind rejected");
        assert_eq!(decode_client_frame(&[MEDIA_VIDEO]), None, "short frame rejected");
        assert_eq!(decode_server_frame(&[0, 0, 0, 1, MEDIA_VIDEO]), None, "short server frame");

        let too_big = vec![0u8; MEDIA_FRAME_MAX - 1];
        assert_eq!(encode_client_frame(MEDIA_AUDIO_OPUS, 0, &too_big), None, "oversized rejected");
        let mut raw = vec![MEDIA_AUDIO_OPUS, 0];
        raw.extend_from_slice(&too_big);
        assert_eq!(decode_client_frame(&raw), None, "oversized decode rejected");
    }
}

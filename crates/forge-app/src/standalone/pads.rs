//! The gamepads, wherever they come from: gilrs on the desktop, and on Android the app's own
//! ([`Android`]), which reads the activity's key and motion events, as gilrs has no Android.
//! The rest of the app sees one list of pads, each read through [`PadRead`].

use gilrs::{Axis, Button, EventType, GamepadId, Gilrs};

use crate::basics::PadRead;

/// A gamepad, by where it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PadId {
    Gilrs(GamepadId),
    /// An input device of Android, by its id.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Android(i32),
}

/// What happened on a gamepad, as far as the app listens.
pub(crate) enum PadEvent {
    Pressed(Button),
    Axis(Axis, f32),
    Gone,
}

/// Every gamepad the app has.
#[cfg_attr(target_os = "android", derive(Default))]
pub(crate) struct Gamepads {
    pub(crate) gilrs: Option<Gilrs>,
    #[cfg(target_os = "android")]
    pub(crate) android: Android,
}

impl Gamepads {
    /// gilrs' gamepads, if there are any, and on Android the app's own.
    pub(crate) fn new(gilrs: Option<Gilrs>) -> Self {
        #[cfg(target_os = "macos")]
        if gilrs.is_some() {
            crate::home_button::claim();
        }
        Self {
            gilrs,
            #[cfg(target_os = "android")]
            android: Android::default(),
        }
    }

    /// The next thing that happened on any of them.
    pub(crate) fn next_event(&mut self) -> Option<(PadId, PadEvent)> {
        if let Some(gilrs) = &mut self.gilrs {
            while let Some(event) = gilrs.next_event() {
                let id = PadId::Gilrs(event.id);
                match event.event {
                    EventType::ButtonPressed(button, _) => {
                        return Some((id, PadEvent::Pressed(button)));
                    }
                    EventType::AxisChanged(axis, value, _) => {
                        return Some((id, PadEvent::Axis(axis, value)));
                    }
                    EventType::Disconnected => return Some((id, PadEvent::Gone)),
                    _ => {}
                }
            }
        }
        #[cfg(target_os = "android")]
        if let Some((device, event)) = self.android.events.pop_front() {
            return Some((PadId::Android(device), event));
        }
        None
    }

    /// Calls `f` with each connected gamepad.
    pub(crate) fn each(&self, mut f: impl FnMut(PadId, &dyn PadRead)) {
        if let Some(gilrs) = &self.gilrs {
            for (id, pad) in gilrs.gamepads() {
                f(PadId::Gilrs(id), &pad);
            }
        }
        #[cfg(target_os = "android")]
        for (id, pad) in &self.android.pads {
            f(PadId::Android(*id), pad);
        }
    }

    /// What `f` makes of one gamepad, if it is connected.
    pub(crate) fn with<R>(&self, id: PadId, f: impl FnOnce(&dyn PadRead) -> R) -> Option<R> {
        match id {
            PadId::Gilrs(id) => {
                let pad = self.gilrs.as_ref()?.connected_gamepad(id)?;
                Some(f(&pad))
            }
            #[cfg(target_os = "android")]
            PadId::Android(id) => {
                let (_, pad) = self.android.pads.iter().find(|(known, _)| *known == id)?;
                Some(f(pad))
            }
            #[cfg(not(target_os = "android"))]
            PadId::Android(_) => None,
        }
    }

    /// The human-readable name of a connected gamepad, if known.
    pub(crate) fn name(&self, id: PadId) -> Option<String> {
        match id {
            PadId::Gilrs(id) => {
                let pad = self.gilrs.as_ref()?.connected_gamepad(id)?;
                Some(pad.name().to_owned())
            }
            PadId::Android(_) => None,
        }
    }

    /// Whether there are gamepads to read: gilrs', or Android's once one has been heard from.
    pub(crate) fn any(&self) -> bool {
        #[cfg(target_os = "android")]
        if !self.android.pads.is_empty() {
            return true;
        }
        self.gilrs.is_some()
    }

    /// The gilrs ones, for rumble.
    pub(crate) fn gilrs(&mut self) -> Option<&mut Gilrs> {
        self.gilrs.as_mut()
    }
}

/// Android's gamepads: what each holds, from the key and motion events of the activity
/// (`android.rs` feeds them). A pad is known from its first event; Android says nothing here
/// when one is unplugged, so it stays.
#[cfg(target_os = "android")]
#[derive(Default)]
pub(crate) struct Android {
    pub(crate) pads: Vec<(i32, Pad)>,
    pub(crate) events: std::collections::VecDeque<(i32, PadEvent)>,
}

#[cfg(target_os = "android")]
impl Android {
    /// Synchronizes the known gamepad list with Android's live `InputDevice` list so plugged-in
    /// controllers appear immediately (before any button press) and unplugged ones disappear.
    pub(crate) fn sync_devices(&mut self, live: &[(i32, String)]) {
        self.pads.retain(|(id, _)| live.iter().any(|(lid, _)| lid == id));
        for &(id, _) in live {
            if !self.pads.iter().any(|(pid, _)| *pid == id) {
                self.pads.push((id, Pad::default()));
            }
        }
    }

    fn pad(&mut self, device: i32) -> &mut Pad {
        let at = match self.pads.iter().position(|(id, _)| *id == device) {
            Some(at) => at,
            None => {
                self.pads.push((device, Pad::default()));
                self.pads.len() - 1
            }
        };
        &mut self.pads[at].1
    }

    /// A button of `device` went down or up.
    pub(crate) fn button(&mut self, device: i32, button: Button, down: bool) {
        let pad = self.pad(device);
        let was = pad.is_pressed(button);
        pad.set(button, if down { 1.0 } else { 0.0 });
        if down && !was {
            self.events.push_back((device, PadEvent::Pressed(button)));
        }
    }

    /// An axis of `device` is here now, from -1 to 1 (up and right above 0).
    pub(crate) fn axis(&mut self, device: i32, axis: Axis, value: f32) {
        let pad = self.pad(device);
        let at = AXES.iter().position(|a| *a == axis).expect("one of AXES");
        if pad.axes[at] != value {
            pad.axes[at] = value;
            self.events.push_back((device, PadEvent::Axis(axis, value)));
        }
    }

    /// A trigger or a pressure-sensitive button of `device` is pressed this far, from 0 to 1.
    pub(crate) fn pressure(&mut self, device: i32, button: Button, value: f32) {
        let pad = self.pad(device);
        let was = pad.is_pressed(button);
        pad.set(button, value);
        if pad.is_pressed(button) && !was {
            self.events.push_back((device, PadEvent::Pressed(button)));
        }
    }
}

/// The axes an Android pad has, in the order of [`Pad::axes`].
#[cfg(target_os = "android")]
const AXES: [Axis; 4] = [Axis::LeftStickX, Axis::LeftStickY, Axis::RightStickX, Axis::RightStickY];

/// How far a button with a pressure is pressed when it counts as held, as gilrs has it for
/// triggers.
#[cfg(target_os = "android")]
const HELD: f32 = 0.5;

/// What one Android gamepad holds.
#[cfg(target_os = "android")]
#[derive(Default)]
pub(crate) struct Pad {
    /// How far each button is pressed, by gilrs' button.
    buttons: Vec<(Button, f32)>,
    axes: [f32; 4],
}

#[cfg(target_os = "android")]
impl Pad {
    fn set(&mut self, button: Button, value: f32) {
        match self.buttons.iter_mut().find(|(b, _)| *b == button) {
            Some((_, v)) => *v = value,
            None => self.buttons.push((button, value)),
        }
    }
}

#[cfg(target_os = "android")]
impl PadRead for Pad {
    fn is_pressed(&self, button: Button) -> bool {
        self.pressure(button) >= HELD
    }

    fn value(&self, axis: Axis) -> f32 {
        AXES.iter().position(|a| *a == axis).map_or(0.0, |at| self.axes[at])
    }

    fn pressure(&self, button: Button) -> f32 {
        self.buttons.iter().find(|(b, _)| *b == button).map_or(0.0, |(_, v)| *v)
    }
}

//! The gamepads, wherever they come from: gilrs on the desktop, on Android the app's own
//! ([`Android`]), and on iOS Apple's GameController framework ([`Ios`]), as gilrs has neither.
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
    /// An Apple GameController device on iOS, keyed by controller object address.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    Ios(usize),
}

/// What happened on a gamepad, as far as the app listens.
pub(crate) enum PadEvent {
    Pressed(Button),
    Axis(Axis, f32),
    Gone,
}

/// Every gamepad the app has.
#[cfg_attr(any(target_os = "android", target_os = "ios"), derive(Default))]
pub(crate) struct Gamepads {
    pub(crate) gilrs: Option<Gilrs>,
    #[cfg(target_os = "android")]
    pub(crate) android: Android,
    #[cfg(target_os = "ios")]
    pub(crate) ios: Ios,
}

impl Gamepads {
    /// gilrs' gamepads, if there are any, and on mobile the platform's own.
    pub(crate) fn new(gilrs: Option<Gilrs>) -> Self {
        #[cfg(target_os = "macos")]
        if gilrs.is_some() {
            crate::home_button::claim();
        }
        #[cfg(target_os = "ios")]
        crate::home_button::claim();
        Self {
            gilrs,
            #[cfg(target_os = "android")]
            android: Android::default(),
            #[cfg(target_os = "ios")]
            ios: Ios::new(),
        }
    }

    /// Samples platform gamepad state once per frame before draining events.
    pub(crate) fn poll(&mut self) {
        #[cfg(target_os = "ios")]
        self.ios.poll();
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
        #[cfg(target_os = "ios")]
        if let Some((device, event)) = self.ios.events.pop_front() {
            return Some((PadId::Ios(device), event));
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
        #[cfg(target_os = "ios")]
        for (id, _, pad) in &self.ios.pads {
            f(PadId::Ios(*id), pad);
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
            #[cfg(target_os = "ios")]
            PadId::Ios(id) => {
                let (_, _, pad) = self.ios.pads.iter().find(|(known, _, _)| *known == id)?;
                Some(f(pad))
            }
            #[cfg(not(target_os = "ios"))]
            PadId::Ios(_) => None,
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
            #[cfg(target_os = "ios")]
            PadId::Ios(id) => {
                self.ios.pads.iter().find(|(known, _, _)| *known == id).map(|(_, n, _)| n.clone())
            }
            #[cfg(not(target_os = "ios"))]
            PadId::Ios(_) => None,
        }
    }

    /// Whether there is a gamepad subsystem to check (including hot-plug detection on desktop/iOS).
    pub(crate) fn any(&self) -> bool {
        #[cfg(target_os = "android")]
        if !self.android.pads.is_empty() {
            return true;
        }
        #[cfg(target_os = "ios")]
        {
            true
        }
        #[cfg(not(target_os = "ios"))]
        self.gilrs.is_some()
    }

    /// Whether at least one physical gamepad is currently connected (needs 60 Hz polling).
    /// When `false` on desktop/iOS, the UI shell drops from 62.5 Hz to slow hot-plug polling so
    /// idle CPU stays near 0%.
    pub(crate) fn connected_any(&self) -> bool {
        #[cfg(target_os = "android")]
        if !self.android.pads.is_empty() {
            return true;
        }
        #[cfg(target_os = "ios")]
        if !self.ios.pads.is_empty() {
            return true;
        }
        self.gilrs.as_ref().is_some_and(|g| g.gamepads().any(|(_, pad)| pad.is_connected()))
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

/// iOS gamepads via Apple's `GCController` framework (MFi, Xbox, DualSense, Switch Pro, Backbone).
#[cfg(target_os = "ios")]
#[derive(Default)]
pub(crate) struct Ios {
    pub(crate) pads: Vec<(usize, String, Pad)>,
    pub(crate) events: std::collections::VecDeque<(usize, PadEvent)>,
    last_home_count: u64,
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code, reason = "reading Apple GCController state on the main thread")]
impl Ios {
    pub(crate) fn new() -> Self {
        Self {
            pads: Vec::new(),
            events: std::collections::VecDeque::new(),
            last_home_count: crate::home_button::press_count(),
        }
    }

    /// Polls every connected `GCController` and queues press/axis/disconnect events.
    pub(crate) fn poll(&mut self) {
        use objc2_game_controller::{GCController, GCDevice};

        // SAFETY: `GCController::controllers()` is read on the main thread.
        let controllers = unsafe { GCController::controllers() };
        let mut live_ids = Vec::with_capacity(controllers.len());
        let now_home = crate::home_button::press_count();
        let mut latched_home = now_home != self.last_home_count;
        self.last_home_count = now_home;
        for controller in controllers {
            let id = (&*controller as *const GCController) as usize;
            live_ids.push(id);
            let Some(ext) = (unsafe { controller.extendedGamepad() }) else {
                continue;
            };
            let name = unsafe { controller.vendorName() }
                .map_or_else(|| "Game Controller".to_owned(), |s| s.to_string());
            let at = match self.pads.iter().position(|(known, _, _)| *known == id) {
                Some(at) => at,
                None => {
                    crate::home_button::claim();
                    self.pads.push((id, name, Pad::default()));
                    self.pads.len() - 1
                }
            };
            let pad = &mut self.pads[at].2;
            {
                let mut update_button = |button: Button, pressed: bool, value: f32| {
                    let was = pad.is_pressed(button);
                    let next =
                        if pressed { value.max(HELD) } else { value.clamp(0.0, HELD - 0.01) };
                    pad.set(button, next);
                    if pad.is_pressed(button) && !was {
                        self.events.push_back((id, PadEvent::Pressed(button)));
                    }
                };
                unsafe {
                    let a = ext.buttonA();
                    update_button(Button::South, a.isPressed(), a.value());
                    let b = ext.buttonB();
                    update_button(Button::East, b.isPressed(), b.value());
                    let x = ext.buttonX();
                    update_button(Button::West, x.isPressed(), x.value());
                    let y = ext.buttonY();
                    update_button(Button::North, y.isPressed(), y.value());

                    let dpad = ext.dpad();
                    let up = dpad.up();
                    update_button(Button::DPadUp, up.isPressed(), up.value());
                    let down = dpad.down();
                    update_button(Button::DPadDown, down.isPressed(), down.value());
                    let left = dpad.left();
                    update_button(Button::DPadLeft, left.isPressed(), left.value());
                    let right = dpad.right();
                    update_button(Button::DPadRight, right.isPressed(), right.value());

                    let l1 = ext.leftShoulder();
                    update_button(Button::LeftTrigger, l1.isPressed(), l1.value());
                    let r1 = ext.rightShoulder();
                    update_button(Button::RightTrigger, r1.isPressed(), r1.value());
                    let l2 = ext.leftTrigger();
                    update_button(Button::LeftTrigger2, l2.isPressed(), l2.value());
                    let r2 = ext.rightTrigger();
                    update_button(Button::RightTrigger2, r2.isPressed(), r2.value());

                    let menu = ext.buttonMenu();
                    update_button(Button::Start, menu.isPressed(), menu.value());
                    if let Some(opts) = ext.buttonOptions() {
                        update_button(Button::Select, opts.isPressed(), opts.value());
                    }
                    let take_home = std::mem::take(&mut latched_home);
                    if let Some(home) = ext.buttonHome() {
                        update_button(Button::Mode, home.isPressed() || take_home, home.value());
                    } else if take_home {
                        update_button(Button::Mode, true, 1.0);
                    }
                    if let Some(l3) = ext.leftThumbstickButton() {
                        update_button(Button::LeftThumb, l3.isPressed(), l3.value());
                    }
                    if let Some(r3) = ext.rightThumbstickButton() {
                        update_button(Button::RightThumb, r3.isPressed(), r3.value());
                    }
                }
            }
            let mut update_axis = |axis: Axis, value: f32| {
                let idx = AXES.iter().position(|a| *a == axis).expect("one of AXES");
                if (pad.axes[idx] - value).abs() > 0.002 {
                    pad.axes[idx] = value;
                    self.events.push_back((id, PadEvent::Axis(axis, value)));
                }
            };
            unsafe {
                let lstick = ext.leftThumbstick();
                update_axis(Axis::LeftStickX, lstick.xAxis().value());
                update_axis(Axis::LeftStickY, lstick.yAxis().value());
                let rstick = ext.rightThumbstick();
                update_axis(Axis::RightStickX, rstick.xAxis().value());
                update_axis(Axis::RightStickY, rstick.yAxis().value());
            }
        }
        let mut gone = Vec::new();
        self.pads.retain(|(id, _, _)| {
            let keep = live_ids.contains(id);
            if !keep {
                gone.push(*id);
            }
            keep
        });
        for id in gone {
            self.events.push_back((id, PadEvent::Gone));
        }
    }
}

/// The axes a mobile pad has, in the order of [`Pad::axes`].
#[cfg(any(target_os = "android", target_os = "ios"))]
const AXES: [Axis; 4] = [Axis::LeftStickX, Axis::LeftStickY, Axis::RightStickX, Axis::RightStickY];

/// How far a button with a pressure is pressed when it counts as held, as gilrs has it for
/// triggers.
#[cfg(any(target_os = "android", target_os = "ios"))]
const HELD: f32 = 0.5;

/// What one Android or iOS gamepad holds.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(Default)]
pub(crate) struct Pad {
    /// How far each button is pressed, by gilrs' button.
    buttons: Vec<(Button, f32)>,
    axes: [f32; 4],
}

#[cfg(any(target_os = "android", target_os = "ios"))]
impl Pad {
    fn set(&mut self, button: Button, value: f32) {
        match self.buttons.iter_mut().find(|(b, _)| *b == button) {
            Some((_, v)) => *v = value,
            None => self.buttons.push((button, value)),
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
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

//! **A view's bar over a game on Android** ([`GameBar`]). The GPU draws it over the picture and the
//! controls on the screen, when it changed. It has the window without its edges (the camera, the
//! navigation bar), and stands on the system's keyboard while that is open.

use std::time::Instant;

use android_activity::input::{MotionAction, MotionEvent};

use crate::shell::{Button, DisplayMetrics, GameBar, PAD_TURN, Pointer};
use crate::standalone::App;
use crate::ui_gpu::{UiCmd, UiFrame, UiGrad};

/// How far a finger moves before it scrolls, in the window's points.
const SLOP: f64 = 10.0;
/// The points of one of [`GameBar::wheel`]'s lines.
const LINE: f64 = 40.0;
/// How fast a scroll that was let go slows down, for each second.
const FRICTION: f64 = 4.0;
/// How long a finger may rest before it lets go, for the scroll to go on, in milliseconds.
const REST: u128 = 80;

/// The finger on the bar: it has one at a time, and the game has the others.
struct Finger {
    id: i32,
    down: (f64, f64),
    last: (f64, f64),
    when: Instant,
    /// It scrolls once it moved, and else it taps ([`GameBar::scrolls_at`]).
    scrolls: bool,
    /// Which way it scrolls: along the width, or the height.
    across: Option<bool>,
    /// Lines for each second.
    speed: f64,
}

/// A scroll that was let go: where, how fast (lines for each second), and since when.
struct Coast {
    at: (f64, f64),
    speed: f64,
    since: Instant,
}

/// The bar as the game's loop has it.
#[derive(Default)]
pub(super) struct Bar {
    shown: bool,
    /// The GPU does not draw it, which was said.
    failed: bool,
    /// Its part of the window (`x`, `y`, width and height), and the GPU context that has it.
    place: [u32; 4],
    epoch: u64,
    inset: u32,
    scale: f64,
    finger: Option<Finger>,
    coast: Option<Coast>,
    /// How often it was tapped while it took text: the keyboard comes back then.
    taps: u32,
    frame: UiFrame,
    layer: UiFrame,
}

impl Bar {
    /// The pixels at the window's bottom that are not the game's.
    pub(super) fn inset(&self) -> u32 {
        if self.shown { self.inset } else { 0 }
    }

    /// Which asking the system's keyboard is open for, while the bar takes text.
    pub(super) fn keyboard(&self, bar: &dyn GameBar) -> Option<u32> {
        (self.shown && bar.typing()).then_some(self.taps)
    }

    /// When it moves by itself.
    pub(super) fn next(&self, bar: &dyn GameBar) -> Option<Instant> {
        let coasts = self.coast.as_ref().map(|coast| coast.since + PAD_TURN);
        [bar.next(), coasts].into_iter().flatten().min()
    }

    /// Android's Back, which closes what is open on it: whether there was something.
    pub(super) fn back(&self, bar: &mut dyn GameBar) -> bool {
        if !self.shown || !bar.is_open() {
            return false;
        }
        if bar.typing() {
            bar.text("\u{1b}");
        } else {
            bar.press(Button::East);
        }
        true
    }

    /// What the fingers do: whether that was the bar's alone.
    pub(super) fn touch(&mut self, bar: &mut dyn GameBar, motion: &MotionEvent<'_>) -> bool {
        if !self.shown {
            return false;
        }
        let place = |x: f32, y: f32| {
            (f64::from(x) - f64::from(self.place[0]), f64::from(y) - f64::from(self.place[1]))
        };
        match motion.action() {
            MotionAction::Down | MotionAction::PointerDown => {
                let finger = motion.pointer_at_index(motion.pointer_index());
                let at = place(finger.x(), finger.y());
                self.down(bar, finger.pointer_id(), at)
            }
            MotionAction::Move => {
                let Some(id) = self.finger.as_ref().map(|finger| finger.id) else { return false };
                let at = motion
                    .pointers()
                    .find(|finger| finger.pointer_id() == id)
                    .map(|finger| place(finger.x(), finger.y()));
                if let Some(at) = at {
                    self.moved(bar, at);
                }
                motion.pointer_count() == 1
            }
            MotionAction::Up | MotionAction::PointerUp => {
                let id = motion.pointer_at_index(motion.pointer_index()).pointer_id();
                let Some(finger) = self.finger.take_if(|finger| finger.id == id) else {
                    return false;
                };
                self.up(bar, finger);
                true
            }
            MotionAction::Cancel => {
                if self.finger.take().is_some_and(|finger| !finger.scrolls) {
                    bar.pointer((-1.0, -1.0), Pointer::Up);
                }
                false
            }
            _ => false,
        }
    }

    fn down(&mut self, bar: &mut dyn GameBar, id: i32, at: (f64, f64)) -> bool {
        self.coast = None;
        let inside = at.0 >= 0.0
            && at.1 >= 0.0
            && at.0 < f64::from(self.place[2])
            && at.1 < f64::from(self.place[3]);
        if self.finger.is_some() || !inside {
            return false;
        }
        bar.pointer(at, Pointer::Move);
        let scrolls = bar.scrolls_at(at);
        if !scrolls && !bar.pointer(at, Pointer::Down) {
            return false;
        }
        let when = Instant::now();
        self.finger =
            Some(Finger { id, down: at, last: at, when, scrolls, across: None, speed: 0.0 });
        true
    }

    fn moved(&mut self, bar: &mut dyn GameBar, at: (f64, f64)) {
        let Some(finger) = &mut self.finger else { return };
        if !finger.scrolls {
            finger.last = at;
            bar.pointer(at, Pointer::Move);
            return;
        }
        let far = (at.0 - finger.down.0, at.1 - finger.down.1);
        if finger.across.is_none() {
            if far.0.hypot(far.1) < SLOP * self.scale {
                return;
            }
            finger.across = Some(far.0.abs() > far.1.abs());
        }
        let by = (finger.last.0 - at.0, finger.last.1 - at.1);
        let lines = if finger.across == Some(true) { by.0 } else { by.1 } / (LINE * self.scale);
        let passed = finger.when.elapsed().as_secs_f64().max(0.001);
        finger.speed = finger.speed * 0.4 + lines / passed * 0.6;
        finger.when = Instant::now();
        finger.last = at;
        bar.wheel(finger.down, lines as f32);
    }

    fn up(&mut self, bar: &mut dyn GameBar, finger: Finger) {
        if !finger.scrolls {
            bar.pointer(finger.last, Pointer::Up);
            self.taps += u32::from(bar.typing());
        } else if finger.across.is_none() {
            bar.pointer(finger.down, Pointer::Down);
            bar.pointer(finger.down, Pointer::Up);
            self.taps += u32::from(bar.typing());
        } else if finger.when.elapsed().as_millis() < REST && finger.speed.abs() > 2.0 {
            self.coast =
                Some(Coast { at: finger.down, speed: finger.speed, since: Instant::now() });
        }
        // No finger is over it now.
        bar.pointer((-1.0, -1.0), Pointer::Move);
    }

    fn hide(&mut self, app: &mut App) {
        app.set_host_bar_open(false);
        self.finger = None;
        self.coast = None;
        if std::mem::take(&mut self.shown) {
            app.set_host_layer(None, [0; 4]);
        }
    }

    /// Brings it up to date: the hotkeys and presses that are its, what the person asked for on
    /// it, and its picture. `keyboard` is what the system's keyboard covers.
    pub(super) fn sync(
        &mut self,
        app: &mut App,
        bar: Option<&mut dyn GameBar>,
        metrics: DisplayMetrics,
        keyboard: u32,
    ) {
        let hotkeys = app.take_host_hotkeys();
        let presses = app.take_host_presses();
        let window = app.window_pixels();
        let Some(bar) = bar else { return self.hide(app) };
        for action in hotkeys {
            bar.hotkey(action);
        }
        if app.host_menu_open() || !bar.shows() || window.0 == 0 || window.1 == 0 || self.failed {
            return self.hide(app);
        }
        for press in presses {
            bar.press(match press {
                forge_menu::Press::Up => Button::Up,
                forge_menu::Press::Down => Button::Down,
                forge_menu::Press::Left => Button::Left,
                forge_menu::Press::Right => Button::Right,
                forge_menu::Press::Select | forge_menu::Press::Save => Button::South,
                forge_menu::Press::Back | forge_menu::Press::Close => Button::East,
            });
        }
        if bar.leaves() {
            crate::control::Control::quit(app);
            return;
        }
        // An activity has all of the screen.
        let _ = bar.wants_fullscreen();
        if bar.wants_menu() {
            app.toggle_menu();
            return self.hide(app);
        }
        if let Some(Coast { at, speed, since }) = self.coast.take() {
            let passed = since.elapsed().as_secs_f64().min(0.1);
            bar.wheel(at, (speed * passed) as f32);
            let speed = speed * (-FRICTION * passed).exp();
            if speed.abs() > 0.5 {
                self.coast = Some(Coast { at, speed, since: Instant::now() });
            }
        }
        app.set_host_bar_open(bar.is_open());
        self.scale = f64::from(metrics.scale.max(1.0));
        let [left, top, right, bottom] = metrics.insets.map(|edge| edge.max(0.0) as u32);
        let place = [
            left,
            top,
            window.0.saturating_sub(left + right).max(1),
            window.1.saturating_sub(top + bottom.max(keyboard)).max(1),
        ];
        let moved = !self.shown || place != self.place || app.gpu_epoch() != self.epoch;
        if !(bar.changed() | bar.layer_changed() | moved) {
            return;
        }
        (self.place, self.epoch) = (place, app.gpu_epoch());
        self.frame.begin((place[2], place[3]), self.epoch);
        self.frame.clear = [0; 4];
        bar.set_scale(metrics.scale);
        bar.set_gpu(true);
        let mut drawn = app.is_gpu_accelerated() && bar.draw_gpu(&mut self.frame);
        if drawn && let Some([x, y, w, h]) = bar.layer().filter(|part| part[2].min(part[3]) >= 1.0)
        {
            self.layer.begin((w as u32, h as u32), self.epoch);
            drawn = bar.draw_layer(&mut self.layer);
            put(&mut self.frame, &mut self.layer, (x.floor(), y.floor()));
        }
        self.shown = drawn && app.set_host_layer(Some(&self.frame), place.map(|v| v as i32));
        if !self.shown {
            log::warn!(target: "app", "the GPU does not draw the bar over the game");
            self.failed = true;
        }
        // The game stays where it is while somebody types.
        if keyboard <= bottom {
            self.inset = match bar.inset() {
                0 => 0,
                takes => takes + bottom,
            };
        }
    }
}

/// Puts what was recorded in `part` into `frame`, at a point of it.
fn put(frame: &mut UiFrame, part: &mut UiFrame, (x, y): (f32, f32)) {
    frame.uploads.append(&mut part.uploads);
    frame.releases.append(&mut part.releases);
    let (w, h) = (part.size.0 as i32, part.size.1 as i32);
    let all = UiCmd::Clip([x as i32, y as i32, w, h]);
    frame.commands.push(all);
    frame.commands.push(UiCmd::Rect {
        rect: [x, y, w as f32, h as f32],
        radius: 0.0,
        chamfer: 0.0,
        stroke: 0.0,
        color0: part.clear,
        color1: part.clear,
        grad: UiGrad::Solid,
    });
    for mut command in part.commands.drain(..) {
        match &mut command {
            UiCmd::Clip([cx, cy, cw, ch]) => {
                let (right, below) = ((*cx + *cw).min(w), (*cy + *ch).min(h));
                (*cx, *cy) = ((*cx).max(0), (*cy).max(0));
                (*cw, *ch) = ((right - *cx).max(0), (below - *cy).max(0));
                (*cx, *cy) = (*cx + x as i32, *cy + y as i32);
            }
            UiCmd::Unclip => command = all,
            UiCmd::Rect { rect, .. }
            | UiCmd::Shadow { rect, .. }
            | UiCmd::DotGrid { rect, .. }
            | UiCmd::Image { rect, .. } => {
                rect[0] += x;
                rect[1] += y;
            }
            UiCmd::RadialGlow { center, .. } => {
                center[0] += x;
                center[1] += y;
            }
        }
        frame.commands.push(command);
    }
    frame.commands.push(UiCmd::Unclip);
}

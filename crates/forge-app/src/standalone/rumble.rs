//! Rumble on gamepads: with gilrs' force feedback, or on Android with the input device's own
//! vibrators (`android.rs`). A gilrs gamepad has two effects, one for its strong (low) motor and
//! one for its weak (high) motor, made when it first rumbles. A motor's strength changes only
//! when the console's does.

use gilrs::ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Replay, Ticks};
use gilrs::{GamepadId, Gilrs};

use super::PLAYERS;
use super::pads::PadId;

/// What has to be done to a gamepad's motor.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// It starts, this strongly.
    Start(f32),
    /// It goes on, this strongly.
    Strength(f32),
    Stop,
}

/// What changes when a motor that was this strong is to be that strong. Nothing changes for the
/// same strength.
fn change(before: f32, now: f32) -> Option<Change> {
    match (before > 0.0, now > 0.0) {
        _ if before == now => None,
        (false, true) => Some(Change::Start(now)),
        (true, true) => Some(Change::Strength(now)),
        (true, false) => Some(Change::Stop),
        (false, false) => None,
    }
}

/// How strong a console says that its controller rumbles: from 0 to 1, and 0 for what is not a
/// number.
fn strength(value: f32) -> f32 {
    if value.is_nan() { 0.0 } else { value.clamp(0.0, 1.0) }
}

#[derive(Default)]
struct Motor {
    /// The gilrs gamepad and its effects, strong and weak, once it has rumbled.
    effect: Option<(GamepadId, [Effect; 2])>,
    /// The Android gamepad that rumbles, once it has.
    android: Option<i32>,
    /// How strong each is now.
    strength: [f32; 2],
    /// A gamepad that cannot rumble, so that it is not tried again.
    cannot: Option<PadId>,
}

/// The players' gamepads that rumble.
#[derive(Default)]
pub struct Rumble {
    motors: [Motor; PLAYERS],
}

impl Rumble {
    /// Lets a player's gamepad's motors, strong and weak, rumble this strongly. Nothing is done
    /// for one that does that already.
    pub fn set(
        &mut self,
        gilrs: Option<&mut Gilrs>,
        player: usize,
        pad: Option<PadId>,
        values: [f32; 2],
    ) {
        let motor = &mut self.motors[player];
        let now = (motor.effect.as_ref().map(|(id, _)| PadId::Gilrs(*id)))
            .or(motor.android.map(PadId::Android));
        if now.is_some() && now != pad {
            // It has another gamepad now, or none.
            stop(motor);
            motor.effect = None;
            motor.android = None;
        }
        let values = values.map(strength);
        let changes = [0, 1].map(|m| change(motor.strength[m], values[m]));
        if changes == [None, None] {
            return;
        }
        let Some(pad) = pad.filter(|pad| motor.cannot != Some(*pad)) else { return };
        let (pad, gilrs) = match (pad, gilrs) {
            (PadId::Gilrs(pad), Some(gilrs)) => (pad, gilrs),
            (PadId::Android(device), _) => {
                match vibrate(device, values) {
                    Ok(()) => {
                        motor.android = Some(device);
                        motor.strength = values;
                    }
                    Err(e) => {
                        log::info!(target: "app", "player {}'s gamepad cannot rumble: {e}", player + 1);
                        motor.cannot = Some(PadId::Android(device));
                    }
                }
                return;
            }
            (PadId::Gilrs(_), None) | (PadId::Ios(_), _) => return,
        };
        if motor.effect.is_none() {
            match effects(gilrs, pad) {
                Ok(effects) => motor.effect = Some((pad, effects)),
                Err(e) => {
                    log::info!(target: "app", "player {}'s gamepad cannot rumble: {e}", player + 1);
                    motor.cannot = Some(PadId::Gilrs(pad));
                    return;
                }
            }
        }
        let Some((_, effects)) = &motor.effect else { return };
        for (effect, change) in effects.iter().zip(changes) {
            let done = match change {
                None => Ok(()),
                Some(Change::Start(gain)) => effect.set_gain(gain).and_then(|()| effect.play()),
                Some(Change::Strength(gain)) => effect.set_gain(gain),
                Some(Change::Stop) => effect.stop(),
            };
            if let Err(e) = done {
                log::warn!(target: "app", "player {}'s gamepad: {e}", player + 1);
            }
        }
        motor.strength = values;
    }

    /// Stops every gamepad: the menu is open, the game stopped or the program ends.
    pub fn stop(&mut self) {
        self.motors.iter_mut().for_each(stop);
    }
}

fn stop(motor: &mut Motor) {
    if let Some(device) = motor.android
        && motor.strength != [0.0; 2]
        && let Err(e) = vibrate(device, [0.0; 2])
    {
        log::warn!(target: "app", "a gamepad does not stop rumbling: {e}");
    }
    if let Some((_, effects)) = &motor.effect {
        for (effect, strength) in effects.iter().zip(motor.strength) {
            if strength > 0.0
                && let Err(e) = effect.stop()
            {
                log::warn!(target: "app", "a gamepad does not stop rumbling: {e}");
            }
        }
    }
    motor.strength = [0.0; 2];
}

/// Lets an Android gamepad's motors, strong and weak, rumble this strongly, until it is told
/// again: none of them stops it.
fn vibrate(device: i32, values: [f32; 2]) -> Result<(), String> {
    #[cfg(target_os = "android")]
    return super::android::vibrate(device, values);
    #[cfg(not(target_os = "android"))]
    {
        let _ = (device, values);
        Err("there is no Android here".into())
    }
}

/// Two effects that rumble until they are stopped, as strongly as their gains: the strong
/// motor's, and the weak one's.
fn effects(gilrs: &mut Gilrs, pad: GamepadId) -> Result<[Effect; 2], gilrs::ff::Error> {
    let scheduling = Replay { play_for: Ticks::from_ms(1000), ..Replay::default() };
    let effect = |gilrs: &mut Gilrs, kind| {
        EffectBuilder::new()
            .add_effect(BaseEffect { kind, scheduling, ..BaseEffect::default() })
            .gamepads(&[pad])
            .gain(0.0)
            .finish(gilrs)
    };
    let strong = effect(gilrs, BaseEffectType::Strong { magnitude: u16::MAX })?;
    let weak = effect(gilrs, BaseEffectType::Weak { magnitude: u16::MAX })?;
    Ok([strong, weak])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_motor_is_told_only_what_changes() {
        assert_eq!(change(0.0, 0.0), None);
        assert_eq!(change(0.5, 0.5), None);
        assert_eq!(change(0.0, 1.0), Some(Change::Start(1.0)));
        assert_eq!(change(1.0, 0.25), Some(Change::Strength(0.25)));
        assert_eq!(change(0.25, 0.0), Some(Change::Stop));
    }

    #[test]
    fn what_a_console_says_is_from_0_to_1() {
        assert_eq!([-1.0, 0.5, 7.0, f32::NAN].map(strength), [0.0, 0.5, 1.0, 0.0]);
    }

    #[test]
    fn stopping_what_never_rumbled_does_nothing() {
        let mut rumble = Rumble::default();
        rumble.motors[1].strength = [0.5, 0.25];
        rumble.stop();
        assert!(rumble.motors.iter().all(|motor| motor.strength == [0.0; 2]));
    }
}

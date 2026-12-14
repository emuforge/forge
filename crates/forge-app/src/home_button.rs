//! **A gamepad's home button opens the app's menu, and not macOS's game overlay.** macOS's Game
//! Controller framework gives the home button (guide, Xbox, PS) to the system, which opens its
//! game overlay, unless the app in front asks for it. The way that Apple gives for that is
//! `preferredSystemGestureState` set to disabled on the button (macOS 11 and later). This does
//! it for each controller that macOS knows now, and for each one as it connects. It holds only
//! while the app is in front, and gilrs, which reads the gamepads, still gets the press.
//!
//! **macOS honours it for an app, and not for a bare program.** Run as `<id>.app`, which says
//! that it is a game (`LSSupportsGameMode`, from forge's `release/build-macos.sh`), the home
//! button opened the app's menu; the same program run by itself from a terminal still opened
//! the system's overlay (macOS 27.2.1, an Xbox controller).
#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Once;
#[cfg(target_os = "ios")]
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue};
#[cfg(target_os = "ios")]
use objc2_game_controller::GCControllerButtonInput;
use objc2_game_controller::{
    GCController, GCControllerDidConnectNotification, GCSystemGestureState,
};

/// Monotonic count of Home/Guide button presses delivered asynchronously by GameController on iOS
/// so every independent gamepad poller (shell and in-game app) observes brief taps without
/// stealing from each other.
#[cfg(target_os = "ios")]
static HOME_PRESS_COUNT: AtomicU64 = AtomicU64::new(0);

/// Current count of observed iOS Home/Guide button presses.
#[cfg(target_os = "ios")]
pub(crate) fn press_count() -> u64 {
    HOME_PRESS_COUNT.load(Ordering::Acquire)
}

/// Asks for the home button of every controller, now and when one connects. It runs on the main
/// thread, as the app's event loop does.
pub(crate) fn claim() {
    static OBSERVING: Once = Once::new();
    OBSERVING.call_once(|| {
        let connected = RcBlock::new(|_: NonNull<NSNotification>| claim_connected());
        // SAFETY: the name is the framework's constant; there is no object to match; the main
        // queue runs the block on the main thread, where the controllers are used; and the block
        // keeps nothing that is not `Send`. The observer stays for as long as the app runs.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(GCControllerDidConnectNotification),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &connected,
            )
        };
        std::mem::forget(observer);
    });
    claim_connected();
}

/// Asks for the home button of each controller that is connected.
fn claim_connected() {
    // SAFETY: the framework's list of controllers, and their buttons, read on the main thread.
    // Setting the state of a button is what Apple's documentation gives for this.
    unsafe {
        let controllers = GCController::controllers();
        log::debug!(target: "app", "GameController knows {} controller(s)", controllers.len());
        for controller in controllers {
            let Some(home) = controller.extendedGamepad().and_then(|pad| pad.buttonHome()) else {
                log::debug!(target: "app", "a game controller has no home button");
                continue;
            };
            home.setPreferredSystemGestureState(GCSystemGestureState::Disabled);
            #[cfg(target_os = "ios")]
            {
                let handler = RcBlock::new(
                    |_: NonNull<GCControllerButtonInput>,
                     _: std::ffi::c_float,
                     pressed: objc2::runtime::Bool| {
                        if pressed.as_bool() {
                            HOME_PRESS_COUNT.fetch_add(1, Ordering::Release);
                            log::info!(target: "app", "iOS controller home button pressed");
                        }
                    },
                );
                let raw = (&*handler as *const block2::DynBlock<_>).cast_mut();
                home.setPressedChangedHandler(raw);
            }
            log::info!(target: "app", "claimed game controller home button");
        }
    }
}

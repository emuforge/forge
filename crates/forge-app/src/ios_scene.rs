//! **UIScene lifecycle bridge for iOS 26/27+ SDKs.**
//!
//! `winit 0.30` uses the legacy `UIApplicationDelegate` entry point, while iOS 26/27 SDKs require
//! apps to adopt `UIScene` (`UIApplicationSceneManifest` in `Info.plist`) and attach their
//! `UIWindow` to a `UIWindowScene`.
//!
//! [`register`] ensures the Objective-C runtime knows [`ForgeSceneDelegate`] before
//! `UIApplicationMain` runs, and [`attach_window`] binds `winit`'s `UIWindow` to the connected
//! `UIWindowScene` (whichever order `resumed()` and `scene:willConnectToSession:options:` fire).
#![allow(unsafe_code, reason = "UIKit UISceneDelegate / UIWindowScene bindings")]

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{ClassType, MainThreadMarker, MainThreadOnly, Message, define_class};
use objc2_foundation::NSObjectProtocol;
use objc2_ui_kit::{
    UIApplication, UICoordinateSpace, UIScene, UISceneConnectionOptions, UISceneDelegate,
    UISceneSession, UIView, UIWindow, UIWindowScene, UIWindowSceneDelegate,
};

thread_local! {
    static SCENE_WINDOW: RefCell<Option<Retained<UIWindow>>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ForgeSceneDelegate"]
    struct ForgeSceneDelegate;

    unsafe impl NSObjectProtocol for ForgeSceneDelegate {}

    unsafe impl UISceneDelegate for ForgeSceneDelegate {
        #[unsafe(method(scene:willConnectToSession:options:))]
        fn scene_will_connect(
            &self,
            scene: &UIScene,
            _session: &UISceneSession,
            _options: &UISceneConnectionOptions,
        ) {
            let Ok(window_scene) = scene.retain().downcast::<UIWindowScene>() else { return };
            let pending = SCENE_WINDOW.with(|slot| slot.borrow().clone());
            if let Some(window) = pending {
                bind_window_to_scene(&window, &window_scene);
            }
        }
    }

    unsafe impl UIWindowSceneDelegate for ForgeSceneDelegate {
        #[unsafe(method_id(window))]
        fn window(&self) -> Option<Retained<UIWindow>> {
            SCENE_WINDOW.with(|slot| slot.borrow().clone())
        }

        #[unsafe(method(setWindow:))]
        fn set_window(&self, window: Option<&UIWindow>) {
            SCENE_WINDOW.with(|slot| {
                *slot.borrow_mut() = window.map(Message::retain);
            });
        }
    }
);

fn bind_window_to_scene(window: &UIWindow, scene: &UIWindowScene) {
    #[allow(deprecated, reason = "effectiveGeometry requires iOS 26; floor is iOS 16")]
    let bounds = scene.coordinateSpace().bounds();
    window.setWindowScene(Some(scene));
    window.setFrame(bounds);
    window.makeKeyAndVisible();
}

/// Registers `ForgeSceneDelegate` with the Objective-C runtime before `UIApplicationMain` runs.
pub(crate) fn register() {
    let _ = ForgeSceneDelegate::class();
}

/// Attaches `winit`'s `UIWindow` to the active `UIWindowScene` (immediately if connected, or
/// queued until `scene:willConnectToSession:options:` fires).
pub(crate) fn attach_window(view: &UIView) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(window) = view.window() else { return };
    SCENE_WINDOW.with(|slot| {
        *slot.borrow_mut() = Some(window.clone());
    });
    let app = UIApplication::sharedApplication(mtm);
    for scene in app.connectedScenes() {
        if let Ok(window_scene) = scene.downcast::<UIWindowScene>() {
            bind_window_to_scene(&window, &window_scene);
            break;
        }
    }
}

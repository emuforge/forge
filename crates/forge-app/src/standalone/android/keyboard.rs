//! **The system's keyboard** for a view's text fields (`tools/android/Keyboard.java`): it is opened
//! while the view takes text ([`crate::shell::View::keyboard`]), and what is typed comes here from
//! Java's thread.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, PoisonError};

use android_activity::{AndroidApp, AndroidAppWaker};
use jni::JNIEnv;
use jni::objects::{JClass, JString, JValue};
use jni::sys::jint;

use super::documents;

/// What was typed since the last look.
static TYPED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// How many of the window's pixels at its bottom the keyboard covers.
static COVERS: AtomicI32 = AtomicI32::new(0);
/// Wakes the app's loop.
static WAKER: Mutex<Option<AndroidAppWaker>> = Mutex::new(None);

/// The keyboard as a loop of the activity has it.
#[derive(Default)]
pub(super) struct Keyboard {
    /// Which asking it is open for.
    open: Option<u32>,
}

impl Keyboard {
    pub(super) fn new(app: &AndroidApp) -> Self {
        *WAKER.lock().unwrap_or_else(PoisonError::into_inner) = Some(app.create_waker());
        let _ = typed();
        Self::default()
    }

    /// Opens it for text that is taken now, again when it is asked for once more, or closes it.
    /// `sends` is a line at a time, as in a chat.
    pub(super) fn want(&mut self, asked: Option<u32>, sends: bool) {
        if self.open != asked {
            self.open = asked;
            show(asked.is_some(), sends);
        }
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        self.want(None, false);
    }
}

fn show(on: bool, sends: bool) {
    let asked = documents::call("the keyboard", |env, activity| {
        let args = [JValue::Bool(on.into()), JValue::Bool(sends.into())];
        env.call_method(activity, "showKeyboard", "(ZZ)V", &args).map(|_| ())
    });
    if let Err(e) = asked {
        log::warn!(target: "app", "{e}");
    }
}

/// What was typed since the last call: Backspace as `\u{8}`, Enter as `\r`.
pub(super) fn typed() -> Vec<String> {
    std::mem::take(&mut *TYPED.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Says what was typed as a view and its bar take it: each Backspace and Enter alone.
pub(super) fn each(typed: &str, say: &mut dyn FnMut(&str)) {
    let mut rest = typed;
    while let Some(at) = rest.find(['\u{8}', '\r']) {
        if at > 0 {
            say(&rest[..at]);
        }
        say(&rest[at..=at]);
        rest = &rest[at + 1..];
    }
    if !rest.is_empty() {
        say(rest);
    }
}

/// How many of the window's pixels at its bottom the keyboard covers now.
pub(super) fn covers() -> u32 {
    COVERS.load(Ordering::Acquire).max(0) as u32
}

fn wake() {
    if let Some(waker) = &*WAKER.lock().unwrap_or_else(PoisonError::into_inner) {
        waker.wake();
    }
}

/// `Keyboard.typed`.
#[allow(unsafe_code, reason = "Java finds it by this name")]
#[unsafe(no_mangle)]
extern "system" fn Java_org_emuforge_app_Keyboard_typed(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    text: JString<'_>,
) {
    let Ok(text) = env.get_string(&text).map(String::from) else { return };
    TYPED.lock().unwrap_or_else(PoisonError::into_inner).push(text);
    wake();
}

/// `Keyboard.covers`.
#[allow(unsafe_code, reason = "Java finds it by this name")]
#[unsafe(no_mangle)]
extern "system" fn Java_org_emuforge_app_Keyboard_covers(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    height: jint,
) {
    if COVERS.swap(height, Ordering::AcqRel) != height {
        wake();
    }
}

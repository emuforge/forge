//! **The phone's camera for a room with other people** (`tools/android/RoomCamera.java`, which an
//! APK has with `ANDROID_ROOM=1`), and the question whether it may be used. None of this is for the
//! activity's own thread: each call may wait for the system or for the player.

use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use jni::JNIEnv;
use jni::objects::{GlobalRef, JByteBuffer, JClass, JObject, JObjectArray, JString, JValue};
use jni::sys::{jint, jlong};

use super::documents::call;

/// What separates a camera's id from its name.
const SEPARATOR: char = '\u{1f}';
/// The permission for [`open`].
pub const CAMERA: &str = "android.permission.CAMERA";
/// The permission for [`crate::mic::Mic::open`].
pub const MICROPHONE: &str = "android.permission.RECORD_AUDIO";

/// A picture as the camera gives it: brightness and two colours at half its size, from 0 to 255.
#[derive(Clone, Copy, Debug)]
pub struct Picture<'a> {
    /// The brightness, a byte for each dot.
    pub y: &'a [u8],
    /// The blue difference.
    pub u: &'a [u8],
    /// The red difference.
    pub v: &'a [u8],
    /// The bytes from one row of the brightness to the next.
    pub y_stride: usize,
    /// The bytes from one row of the colours to the next.
    pub uv_stride: usize,
    /// The bytes from one of a colour's samples to the next.
    pub uv_step: usize,
    /// The size in dots.
    pub size: (usize, usize),
    /// How far it is turned clockwise to stand upright, in degrees: 0, 90, 180 or 270.
    pub turn: u32,
}

/// Where the pictures go, on the camera's own thread.
pub type Take = Box<dyn FnMut(&Picture<'_>) + Send>;

/// The camera that runs: its key, and where its pictures go. There is one at a time.
static RUNS: Mutex<Option<(i64, Take, Arc<AtomicBool>)>> = Mutex::new(None);
static KEYS: AtomicI64 = AtomicI64::new(1);

/// Whether the app may use what `permission` is for. The system asks the player the first time.
#[must_use]
pub fn allowed(permission: &str) -> bool {
    let answer = call("the permission", |env, activity| {
        let name = env.new_string(permission)?;
        env.call_method(activity, "allowed", "(Ljava/lang/String;)Z", &[(&name).into()])?.z()
    });
    answer.unwrap_or_else(|e| {
        log::error!(target: "app", "{e}");
        false
    })
}

/// The Java class, which only the activity's own loader finds.
fn class<'a>(env: &mut JNIEnv<'a>, activity: &JObject<'_>) -> jni::errors::Result<JClass<'a>> {
    let loader =
        env.call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
    let name = env.new_string("org.emuforge.app.RoomCamera")?;
    let class = env.call_method(
        &loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
        &[(&name).into()],
    )?;
    Ok(class.l()?.into())
}

/// The cameras, as their ids and names, the one that looks at the player first.
#[must_use]
pub fn list() -> Vec<(String, String)> {
    let all = call("the cameras", |env, activity| {
        let class = class(env, activity)?;
        let signature = "(Landroid/app/Activity;)[Ljava/lang/String;";
        let all = env.call_static_method(class, "list", signature, &[activity.into()])?.l()?;
        let all = JObjectArray::from(all);
        let mut lines = Vec::new();
        for at in 0..env.get_array_length(&all)? {
            let line = JString::from(env.get_object_array_element(&all, at)?);
            lines.push(String::from(env.get_string(&line)?));
        }
        Ok(lines)
    });
    match all {
        Ok(lines) => lines
            .iter()
            .filter_map(|line| line.split_once(SEPARATOR))
            .map(|(id, name)| (id.to_owned(), name.to_owned()))
            .collect(),
        Err(e) => {
            log::warn!(target: "app", "{e}");
            Vec::new()
        }
    }
}

/// An open camera, which is let go when this is dropped.
pub struct RoomCamera {
    java: GlobalRef,
    key: i64,
    front: bool,
    gone: Arc<AtomicBool>,
}

impl RoomCamera {
    /// Whether it looks at the player.
    #[must_use]
    pub fn is_front(&self) -> bool {
        self.front
    }

    /// Whether the system took it away: no more pictures come.
    #[must_use]
    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }
}

impl Drop for RoomCamera {
    fn drop(&mut self) {
        let closed = call("the camera", |env, _| {
            env.call_method(&self.java, "close", "()V", &[]).map(|_| ())
        });
        if let Err(e) = closed {
            log::warn!(target: "app", "{e}");
        }
        // After the picture that is taken now.
        forget(self.key);
    }
}

fn forget(key: i64) {
    let mut runs = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    if runs.as_ref().is_some_and(|(running, ..)| *running == key) {
        *runs = None;
    }
}

/// Opens a camera by its id, once [`allowed`] said yes.
///
/// # Errors
/// Why it does not run.
pub fn open(id: &str, take: Take) -> Result<RoomCamera, String> {
    let key = KEYS.fetch_add(1, Ordering::Relaxed);
    let gone = Arc::<AtomicBool>::default();
    *RUNS.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, take, gone.clone()));
    let opened = call("the camera", |env, activity| {
        let class = class(env, activity)?;
        let library = library(env, activity)?;
        let id = env.new_string(id)?;
        let camera = env
            .call_static_method(
                class,
                "open",
                "(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;J)\
                 Lorg/emuforge/app/RoomCamera;",
                &[activity.into(), (&library).into(), (&id).into(), JValue::Long(key)],
            )?
            .l()?;
        let failed = env.call_method(&camera, "failed", "()Ljava/lang/String;", &[])?.l()?;
        if !failed.is_null() {
            return Ok(Err(String::from(env.get_string(&JString::from(failed))?)));
        }
        let front = env.call_method(&camera, "isFront", "()Z", &[])?.z()?;
        Ok(Ok((env.new_global_ref(camera)?, front)))
    });
    match opened.map_err(|e| e.to_string()).and_then(|opened| opened) {
        Ok((java, front)) => Ok(RoomCamera { java, key, front, gone }),
        Err(why) => {
            forget(key);
            Err(why)
        }
    }
}

/// The name of the app's library, as the manifest has it.
fn library<'a>(env: &mut JNIEnv<'a>, activity: &JObject<'_>) -> jni::errors::Result<JString<'a>> {
    Ok(env.call_method(activity, "library", "()Ljava/lang/String;", &[])?.l()?.into())
}

/// `RoomCamera.picture`.
#[allow(unsafe_code, reason = "Java finds it by this name, and lends it the camera's picture")]
#[unsafe(no_mangle)]
extern "system" fn Java_org_emuforge_app_RoomCamera_picture(
    env: JNIEnv<'_>,
    _class: JClass<'_>,
    key: jlong,
    y: JByteBuffer<'_>,
    u: JByteBuffer<'_>,
    v: JByteBuffer<'_>,
    y_stride: jint,
    uv_stride: jint,
    uv_step: jint,
    width: jint,
    height: jint,
    turn: jint,
) {
    let part = |buffer: &JByteBuffer<'_>| {
        let start = env.get_direct_buffer_address(buffer).unwrap_or(null_mut());
        let len = env.get_direct_buffer_capacity(buffer).unwrap_or(0);
        if start.is_null() {
            return &[][..];
        }
        // SAFETY: the buffer is the picture's, which Java keeps open until this function returns,
        // and no slice of it is kept.
        unsafe { std::slice::from_raw_parts(start, len) }
    };
    let size = |v: jint| usize::try_from(v).unwrap_or(0);
    let picture = Picture {
        y: part(&y),
        u: part(&u),
        v: part(&v),
        y_stride: size(y_stride),
        uv_stride: size(uv_stride),
        uv_step: size(uv_step),
        size: (size(width), size(height)),
        turn: turn.rem_euclid(360) as u32,
    };
    let mut runs = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((running, take, _)) = &mut *runs
        && *running == key
    {
        take(&picture);
    }
}

/// `RoomCamera.gone`.
#[allow(unsafe_code, reason = "Java finds it by this name")]
#[unsafe(no_mangle)]
extern "system" fn Java_org_emuforge_app_RoomCamera_gone(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    key: jlong,
) {
    if let Some((running, _, gone)) = &*RUNS.lock().unwrap_or_else(PoisonError::into_inner)
        && *running == key
    {
        gone.store(true, Ordering::Relaxed);
    }
}

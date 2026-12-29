//! **Folders that Android's folder picker gave** ([`super::Activity::pick_folder`]), read through
//! the picker's grant, which the app keeps when it starts again. Android lets an app read the
//! rest of shared storage by paths only with "all files access", which is every file, written as
//! well as read; a grant is one folder, and only read. Each call goes through forge's activity
//! (`tools/android/ForgeActivity.java`), from any thread.

use std::fs::File;
use std::io;
use std::sync::Mutex;

use jni::JNIEnv;
use jni::objects::{GlobalRef, JObject, JObjectArray, JString, JValue};

use super::VM;

/// The activity, for the threads that read documents.
static ACTIVITY: Mutex<Option<GlobalRef>> = Mutex::new(None);

/// What separates the parts of a document's line from Java: no name has it.
const SEPARATOR: char = '\u{1f}';

/// Keeps the activity for the calls below. The activity calls it when it starts.
pub(super) fn set_activity(activity: &JObject<'_>) {
    let Some(vm) = VM.get() else { return };
    let Ok(env) = vm.attach_current_thread() else { return };
    if let Ok(global) = env.new_global_ref(activity) {
        *ACTIVITY.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(global);
    }
}

/// Calls the activity, on this thread.
pub(crate) fn call<T>(
    what: &str,
    f: impl FnOnce(&mut JNIEnv<'_>, &JObject<'_>) -> jni::errors::Result<T>,
) -> io::Result<T> {
    let failed = |why: &str| io::Error::other(format!("{what}: {why}"));
    let vm = VM.get().ok_or_else(|| failed("no Java VM"))?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .ok_or_else(|| failed("no activity"))?;
    let mut env = vm.attach_current_thread_permanently().map_err(|e| failed(&e.to_string()))?;
    let result = env.with_local_frame(16, |env| f(env, activity.as_obj()));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    result.map_err(|e| failed(&e.to_string()))
}

/// A file or a folder in a folder that the picker gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    /// Its id, for [`list`] and [`open`].
    pub id: String,
    /// Its name.
    pub name: String,
    /// Whether it is a folder.
    pub folder: bool,
    /// Its size in bytes, or 0 when the provider does not say.
    pub size: u64,
    /// When it last changed, in milliseconds since 1970, or 0.
    pub modified: i64,
}

/// A document from the line that Java gives for it.
fn parse(line: &str) -> Option<Document> {
    let mut parts = line.splitn(5, SEPARATOR);
    let folder = parts.next()? == "d";
    let size = parts.next()?.parse().unwrap_or(0);
    let modified = parts.next()?.parse().unwrap_or(0);
    let id = parts.next()?.to_owned();
    let name = parts.next()?.to_owned();
    Some(Document { id, name, folder, size, modified })
}

/// **The files and folders in a folder** of a tree (`content://...`): its top for `None`, or
/// another folder in it by its id.
///
/// # Errors
/// The grant is gone, or the provider cannot list it.
pub fn list(tree: &str, folder: Option<&str>) -> io::Result<Vec<Document>> {
    let lines = call("a picked folder", |env, activity| {
        let tree = JObject::from(env.new_string(tree)?);
        let folder = JObject::from(env.new_string(folder.unwrap_or(""))?);
        let signature = "(Ljava/lang/String;Ljava/lang/String;)[Ljava/lang/String;";
        let array = env
            .call_method(
                activity,
                "listDocuments",
                signature,
                &[JValue::Object(&tree), JValue::Object(&folder)],
            )?
            .l()?;
        if array.is_null() {
            return Ok(None);
        }
        let array = JObjectArray::from(array);
        let mut lines = Vec::new();
        for at in 0..env.get_array_length(&array)? {
            let item = JString::from(env.get_object_array_element(&array, at)?);
            lines.push(String::from(env.get_string(&item)?));
        }
        Ok(Some(lines))
    })?;
    let lines = lines.ok_or_else(|| io::Error::other("the folder cannot be read"))?;
    Ok(lines.iter().filter_map(|line| parse(line)).collect())
}

/// **Opens a file of a tree** by its id, read only.
///
/// # Errors
/// The grant is gone, or the provider cannot open it.
pub fn open(tree: &str, document: &str) -> io::Result<File> {
    let fd = call("a file in a picked folder", |env, activity| {
        let tree = JObject::from(env.new_string(tree)?);
        let document = JObject::from(env.new_string(document)?);
        let signature = "(Ljava/lang/String;Ljava/lang/String;)I";
        env.call_method(
            activity,
            "openDocument",
            signature,
            &[JValue::Object(&tree), JValue::Object(&document)],
        )?
        .i()
    })?;
    if fd < 0 {
        return Err(io::Error::other("the file cannot be read"));
    }
    use std::os::fd::FromRawFd;
    // SAFETY: the descriptor was detached from Java's ParcelFileDescriptor for this call, and
    // nothing else owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// The name that the system shows for a tree, or `None`.
pub fn name(tree: &str) -> Option<String> {
    call("a picked folder", |env, activity| {
        let tree = JObject::from(env.new_string(tree)?);
        let signature = "(Ljava/lang/String;)Ljava/lang/String;";
        let name = env.call_method(activity, "folderName", signature, &[JValue::Object(&tree)])?;
        let name = name.l()?;
        if name.is_null() {
            return Ok(None);
        }
        Ok(Some(String::from(env.get_string(&JString::from(name))?)))
    })
    .ok()
    .flatten()
}

/// Gives the grant of a tree back: the app cannot read it any more.
pub fn release(tree: &str) {
    let released = call("a picked folder", |env, activity| {
        let tree = JObject::from(env.new_string(tree)?);
        let signature = "(Ljava/lang/String;)V";
        env.call_method(activity, "releaseFolder", signature, &[JValue::Object(&tree)])?;
        Ok(())
    });
    if let Err(e) = released {
        log::warn!(target: "app", "{e}");
    }
}

/// Returns the device's default BCP-47 language tag via `java.util.Locale.getDefault().toLanguageTag()`.
pub(crate) fn system_locale_tag() -> Option<String> {
    let vm = VM.get()?;
    let mut env = vm.attach_current_thread().ok()?;
    let res: jni::errors::Result<Option<String>> = env.with_local_frame(8, |env| {
        let locale = env
            .call_static_method("java/util/Locale", "getDefault", "()Ljava/util/Locale;", &[])?
            .l()?;
        if locale.is_null() {
            return Ok(None);
        }
        let tag = env.call_method(locale, "toLanguageTag", "()Ljava/lang/String;", &[])?.l()?;
        if tag.is_null() {
            return Ok(None);
        }
        let text: String = env.get_string(&JString::from(tag))?.into();
        Ok((!text.is_empty()).then_some(text))
    });
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    res.ok().flatten()
}

/// Plain text from Android's clipboard via `ForgeActivity.readClipboard()`, when available.
pub(crate) fn read_clipboard() -> Option<String> {
    call("clipboard", |env, activity| {
        let val = env.call_method(activity, "readClipboard", "()Ljava/lang/String;", &[])?.l()?;
        if val.is_null() {
            return Ok(None);
        }
        let text: String = env.get_string(&JString::from(val))?.into();
        let clean: String = text.chars().filter(|c| !c.is_control() || *c == ' ').collect();
        Ok((!clean.is_empty()).then_some(clean))
    })
    .ok()
    .flatten()
}

/// Currently connected physical Android gamepads as `(device_id, name)` via `InputDevice`.
pub(crate) fn connected_gamepads() -> Vec<(i32, String)> {
    call("connected gamepads", |env, activity| {
        let arr =
            env.call_method(activity, "connectedGamepads", "()[Ljava/lang/String;", &[])?.l()?;
        if arr.is_null() {
            return Ok(Vec::new());
        }
        let arr = JObjectArray::from(arr);
        let len = env.get_array_length(&arr)?;
        let mut out = Vec::new();
        for i in 0..len {
            let item = env.get_object_array_element(&arr, i)?;
            if item.is_null() {
                continue;
            }
            let s: String = env.get_string(&JString::from(item))?.into();
            if let Some((id_s, name)) = s.split_once(SEPARATOR)
                && let Ok(id) = id_s.parse::<i32>()
            {
                out.push((id, name.to_owned()));
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_from_java_is_a_document() {
        let line = "f\u{1f}123\u{1f}456\u{1f}primary:Games/a b.sfc\u{1f}a b.sfc";
        let document = parse(line).expect("a document");
        assert!(!document.folder);
        assert_eq!((document.size, document.modified), (123, 456));
        assert_eq!(document.id, "primary:Games/a b.sfc");
        assert_eq!(document.name, "a b.sfc");
        assert!(parse("d\u{1f}0").is_none());
    }
}

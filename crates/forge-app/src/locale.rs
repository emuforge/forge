//! **Operating-system locale hints** for emuforge front ends and apps.
//!
//! Reads the user's preferred UI language tags from the host platform in BCP-47 form (for example
//! `"en-US"`, `"es-MX"`, `"zh-Hant-TW"`, `"ja-JP"`):
//!
//! - **Override:** `EMUFORGE_LANG` (any non-WASM platform) takes priority for testing and CLI use.
//! - **Linux / Unix:** `LC_ALL`, `LC_MESSAGES`, `LANG`, and `LANGUAGE` (colon-separated fallback
//!   list), stripping POSIX `.encoding` and `@modifier` suffixes and ignoring `C` / `POSIX`.
//! - **Windows:** `GetUserDefaultLocaleName` from `kernel32.dll`.
//! - **macOS / iOS:** `CFLocaleCopyPreferredLanguages` from `CoreFoundation`.
//! - **Android:** `java.util.Locale.getDefault().toLanguageTag()` via JNI.
//! - **WebAssembly:** returns an empty list; the browser host pushes `navigator.languages` /
//!   `navigator.language` explicitly.

/// Normalizes a raw OS or POSIX locale string into a clean BCP-47-like tag.
///
/// Strips POSIX `.codeset` (e.g. `.UTF-8`) and `@modifier` (e.g. `@euro`), replaces `_` with `-`,
/// trims whitespace, and returns `None` for empty strings or POSIX sentinel locales (`C`, `POSIX`).
#[must_use]
pub fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_mod = trimmed.split('@').next().unwrap_or(trimmed);
    let without_enc = without_mod.split('.').next().unwrap_or(without_mod).trim();
    if without_enc.is_empty()
        || without_enc.eq_ignore_ascii_case("c")
        || without_enc.eq_ignore_ascii_case("posix")
    {
        return None;
    }
    let tag = without_enc.replace('_', "-");
    if tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { Some(tag) } else { None }
}

/// Parses a colon-separated locale preference list (such as `LANGUAGE=es_MX:es:en_US`).
#[must_use]
pub fn parse_locale_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw.split(':') {
        if let Some(tag) = normalize_tag(entry)
            && !out.contains(&tag)
        {
            out.push(tag);
        }
    }
    out
}

/// Returns the user's preferred OS locale tags in priority order (most preferred first).
#[must_use]
pub fn system_locales() -> Vec<String> {
    let mut out = Vec::new();
    #[cfg(not(target_family = "wasm"))]
    if let Ok(override_lang) = std::env::var("EMUFORGE_LANG") {
        for tag in parse_locale_list(&override_lang) {
            if !out.contains(&tag) {
                out.push(tag);
            }
        }
    }
    for tag in platform_locales() {
        if !out.contains(&tag) {
            out.push(tag);
        }
    }
    out
}

/// Returns the user's primary OS locale tag, if detected.
#[must_use]
pub fn system_locale() -> Option<String> {
    system_locales().into_iter().next()
}

#[cfg(target_family = "wasm")]
fn platform_locales() -> Vec<String> {
    Vec::new()
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn platform_locales() -> Vec<String> {
    let mut out = Vec::new();
    // GNU gettext precedence: LANGUAGE (colon-separated) when non-empty and LC_ALL/LANG != C,
    // followed by LC_ALL, LC_MESSAGES, and LANG.
    let mut push_var = |name: &str, list: bool| {
        if let Ok(val) = std::env::var(name) {
            if list {
                for tag in parse_locale_list(&val) {
                    if !out.contains(&tag) {
                        out.push(tag);
                    }
                }
            } else if let Some(tag) = normalize_tag(&val)
                && !out.contains(&tag)
            {
                out.push(tag);
            }
        }
    };
    push_var("LC_ALL", false);
    push_var("LANGUAGE", true);
    push_var("LC_MESSAGES", false);
    push_var("LANG", false);
    out
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code, reason = "calls Windows' GetUserDefaultLocaleName in kernel32")]
fn platform_locales() -> Vec<String> {
    const LOCALE_NAME_MAX_LENGTH: usize = 85;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
    }

    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: `buf` is a valid writable UTF-16 buffer of `LOCALE_NAME_MAX_LENGTH` code units.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 1 {
        return Vec::new();
    }
    let slice = &buf[..(len as usize - 1)];
    let raw = String::from_utf16_lossy(slice);
    normalize_tag(&raw).into_iter().collect()
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code, reason = "calls CoreFoundation's CFLocaleCopyPreferredLanguages")]
fn platform_locales() -> Vec<String> {
    use std::ffi::{CStr, c_char, c_void};

    type CFArrayRef = *const c_void;
    type CFStringRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
        fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    let mut out = Vec::new();
    // SAFETY: `CFLocaleCopyPreferredLanguages` returns a newly retained CFArray of CFString or NULL.
    let langs = unsafe { CFLocaleCopyPreferredLanguages() };
    if langs.is_null() {
        return out;
    }
    // SAFETY: `langs` is a valid non-null CFArrayRef owned by this function until `CFRelease`.
    let count = unsafe { CFArrayGetCount(langs) };
    let mut buf = [0u8; 64];
    for idx in 0..count {
        // SAFETY: `idx` is within `0..count` of the valid CFArrayRef `langs`.
        let item = unsafe { CFArrayGetValueAtIndex(langs, idx) } as CFStringRef;
        if item.is_null() {
            continue;
        }
        // SAFETY: `item` is a CFStringRef from `langs` and `buf` is a writable 64-byte buffer.
        let ok = unsafe {
            CFStringGetCString(item, buf.as_mut_ptr().cast::<c_char>(), buf.len() as isize, UTF8)
        };
        if ok != 0
            && let Ok(cstr) = CStr::from_bytes_until_nul(&buf)
            && let Ok(raw) = cstr.to_str()
            && let Some(tag) = normalize_tag(raw)
            && !out.contains(&tag)
        {
            out.push(tag);
        }
    }
    // SAFETY: releases the retained CFArray returned by `CFLocaleCopyPreferredLanguages`.
    unsafe { CFRelease(langs) };
    out
}

#[cfg(target_os = "android")]
fn platform_locales() -> Vec<String> {
    crate::standalone::android::documents::system_locale_tag()
        .and_then(|raw| normalize_tag(&raw))
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_posix_and_bcp47_tags() {
        assert_eq!(normalize_tag("en_US.UTF-8").as_deref(), Some("en-US"));
        assert_eq!(normalize_tag("es_ES.UTF-8@euro").as_deref(), Some("es-ES"));
        assert_eq!(normalize_tag("zh_TW.UTF-8").as_deref(), Some("zh-TW"));
        assert_eq!(normalize_tag("zh-Hant-HK").as_deref(), Some("zh-Hant-HK"));
        assert_eq!(normalize_tag("ja_JP").as_deref(), Some("ja-JP"));
        assert_eq!(normalize_tag("C"), None);
        assert_eq!(normalize_tag("C.UTF-8"), None);
        assert_eq!(normalize_tag("POSIX"), None);
        assert_eq!(normalize_tag("  "), None);
    }

    #[test]
    fn parses_colon_separated_locale_lists() {
        assert_eq!(parse_locale_list("es_MX.UTF-8:es:C:en_US:es_MX"), vec!["es-MX", "es", "en-US"]);
    }
}

//! Makes the KISS Cell font a local font of this process.
//!
//! A font that arrives through `@font-face` is a download as far as the page
//! is concerned, and a page's Content-Security-Policy may forbid it. A local
//! font is not subject to that. So the font is written to a private directory
//! and registered with the platform's font system before Servo starts:
//! CoreText on macOS, fontconfig everywhere else.

use std::path::{Path, PathBuf};

/// Write the font's faces and register them. Failing is not fatal: text mode
/// then relies on the `@font-face` copy, which most pages accept.
pub fn install(faces: &[(&str, &[u8])]) {
    let Some(dir) = private_dir() else { return };
    let mut files = Vec::new();
    for (name, font) in faces {
        let file = dir.join(name);
        if std::fs::read(&file).ok().as_deref() != Some(*font) && std::fs::write(&file, font).is_err() {
            return;
        }
        files.push(file);
    }
    register(&dir, &files);
}

/// A directory only this user can write to.
fn private_dir() -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let uid = unsafe { getuid() };
    let dir = base.join(format!("kiss-fonts-{uid}"));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    // Someone else's directory under a shared /tmp is not to be trusted.
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    (meta.is_dir() && meta.uid() == uid && meta.mode() & 0o022 == 0).then_some(dir)
}

unsafe extern "C" {
    fn getuid() -> u32;
}

#[cfg(target_os = "macos")]
fn register(_dir: &Path, files: &[PathBuf]) {
    use core_foundation::base::TCFType;
    use core_foundation::url::{CFURL, CFURLRef};

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        fn CTFontManagerRegisterFontsForURL(url: CFURLRef, scope: u32, error: *mut *mut std::ffi::c_void) -> bool;
    }
    /// `kCTFontManagerScopeProcess`: the font exists for this process only.
    const SCOPE_PROCESS: u32 = 1;

    for file in files {
        if let Some(url) = CFURL::from_path(file, false) {
            unsafe { CTFontManagerRegisterFontsForURL(url.as_concrete_TypeRef(), SCOPE_PROCESS, std::ptr::null_mut()) };
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn register(dir: &Path, _files: &[PathBuf]) {
    // Servo lists fontconfig's system fonts only, so the directory has to be
    // part of the configuration: ours includes the real one and adds it.
    let system = std::env::var_os("FONTCONFIG_FILE")
        .filter(|file| !file.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/fonts/fonts.conf"));
    let escape = |path: &Path| path.display().to_string().replace('&', "&amp;").replace('<', "&lt;");
    let config = format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<fontconfig>\n\
         <include ignore_missing=\"yes\">{}</include>\n<dir>{}</dir>\n<cachedir>{}</cachedir>\n</fontconfig>\n",
        escape(&system),
        escape(dir),
        escape(&dir.join("cache")),
    );
    let file = dir.join("fonts.conf");
    if std::fs::write(&file, config).is_ok() {
        // Nothing else is running yet: this is the first thing `main` does.
        unsafe { std::env::set_var("FONTCONFIG_FILE", &file) };
    }
}

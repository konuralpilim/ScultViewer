//! Small Win32 helpers: wide strings, DPI awareness, message boxes and the file picker.

use crate::model::EXTENSIONS;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
    OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
};

pub const APP_NAME: &str = "Sculta View";

/// A NUL-terminated UTF-16 copy of `s` for Win32 calls.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Render at the monitor's real pixel density instead of letting Windows blur a bitmap.
pub fn enable_dpi_awareness() {
    // SAFETY: plain call with a predefined context; failure leaves the default awareness.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub fn message_box(text: &str, error: bool) {
    let icon = if error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    let (text, title) = (wide(text), wide(APP_NAME));
    // SAFETY: both strings are NUL-terminated and outlive the modal call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | icon,
        )
    };
}

/// Ask for one or more model files. Returns nothing if the dialog is cancelled.
pub fn pick_files() -> Vec<PathBuf> {
    let types: Vec<String> = EXTENSIONS.iter().map(|ext| format!("*.{ext}")).collect();
    let mut filter = Vec::new();
    for part in ["3D models", types.join(";").as_str(), "All files", "*.*"] {
        filter.extend(OsStr::new(part).encode_wide());
        filter.push(0);
    }
    filter.push(0);
    let title = wide("Open models");
    let mut buf = vec![0u16; 64 * 1024];

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: buf.as_mut_ptr(),
        nMaxFile: buf.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_ALLOWMULTISELECT
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: every pointer in `ofn` refers to a live buffer of the stated size.
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return Vec::new();
    }

    // One file: "C:\dir\file\0\0". Several: "C:\dir\0a.stl\0b.glb\0\0".
    let parts: Vec<&[u16]> = buf
        .split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .collect();
    match parts.as_slice() {
        [] => Vec::new(),
        [single] => vec![PathBuf::from(OsString::from_wide(single))],
        [dir, names @ ..] => {
            let dir = PathBuf::from(OsString::from_wide(dir));
            names
                .iter()
                .map(|n| dir.join(OsString::from_wide(n)))
                .collect()
        }
    }
}

//! Explorer integration for the current user only (HKCU, no admin rights): "Open with" for
//! every type the viewer reads, plus thumbnails and the Preview pane for mesh files, which
//! the add-in DLL next to the executable draws.
//!
//! It takes nothing over. Default apps stay the user's choice, and a type that another
//! program already draws thumbnails or previews for is left to that program.

use sculta_view::addin;
use sculta_view::model::{EXTENSIONS, MESH_EXTENSIONS};
use sculta_view::win::{self, wide, APP_NAME};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_NONE, REG_OPTION_NON_VOLATILE,
    REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

const CLASSES: &str = r"Software\Classes";
const PROG_ID: &str = "ScultaView.Model";

/// The keys under a file type's `ShellEx` that name its thumbnail and its preview handler.
const THUMBNAIL_HANDLER: &str = "{E357FCCD-A995-4576-B01F-234630154E96}";
const PREVIEW_HANDLER: &str = "{8895B1C6-B41F-4C1C-A562-0D564250836F}";
/// Windows' own host process for preview handlers, `prevhost.exe`.
const PREVIEW_HOST: &str = "{6D2B5079-2F0B-48DD-AB7F-97CEC514D30B}";
/// Every preview handler is also listed here by name.
const PREVIEW_LIST: &str = r"Software\Microsoft\Windows\CurrentVersion\PreviewHandlers";

pub fn install() {
    let outcome = std::env::current_exe()
        .map_err(|e| e.to_string())
        .and_then(|exe| {
            add_open_with(&exe)?;
            add_previews(&exe.with_file_name(addin::DLL_NAME))
        });
    notify_shell();
    match outcome {
        Ok(previews) => win::message_box(
            &format!(
                "{APP_NAME} is now listed under \"Open with\" for {}.\n\n{previews}\n\n\
                 If the program moves, run --register again from its new place.",
                list(EXTENSIONS)
            ),
            false,
        ),
        Err(e) => win::message_box(&format!("Registration failed: {e}"), true),
    }
}

fn add_open_with(exe: &Path) -> Result<(), String> {
    let exe_name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let command = format!("\"{}\" \"%1\"", exe.display());
    let prog = format!(r"{CLASSES}\{PROG_ID}");
    set_string(&prog, None, "3D model")?;
    // The viewer has no icon of its own, so do not put a blank one in the corner of thumbnails.
    set_string(&prog, Some("TypeOverlay"), "")?;
    set_string(
        &format!(r"{prog}\DefaultIcon"),
        None,
        &format!("\"{}\",0", exe.display()),
    )?;
    set_string(&format!(r"{prog}\shell\open\command"), None, &command)?;
    let app = format!(r"{CLASSES}\Applications\{exe_name}");
    set_string(&app, Some("FriendlyAppName"), APP_NAME)?;
    set_string(&format!(r"{app}\shell\open\command"), None, &command)?;
    for ext in EXTENSIONS {
        set_string(
            &format!(r"{app}\SupportedTypes"),
            Some(&format!(".{ext}")),
            "",
        )?;
        set_value(
            &format!(r"{CLASSES}\.{ext}\OpenWithProgids"),
            Some(PROG_ID),
            REG_NONE,
            &[],
        )?;
    }
    Ok(())
}

/// Register the add-in for thumbnails and previews. Returns what to tell the user about it.
fn add_previews(dll: &Path) -> Result<String, String> {
    if !dll.is_file() {
        return Ok(format!(
            "Thumbnails and previews were not set up: {} is not next to the program.",
            addin::DLL_NAME
        ));
    }
    let thumbnail = add_class(addin::THUMBNAIL_CLASS, "Sculta View thumbnails", dll)?;
    let preview = add_class(addin::PREVIEW_CLASS, "Sculta View preview", dll)?;
    set_string(
        &format!(r"{CLASSES}\CLSID\{preview}"),
        Some("AppID"),
        PREVIEW_HOST,
    )?;
    set_string(PREVIEW_LIST, Some(&preview), "Sculta View preview")?;
    let thumbnails = add_handler(THUMBNAIL_HANDLER, &thumbnail)?;
    let previews = add_handler(PREVIEW_HANDLER, &preview)?;

    let mut told = format!(
        "Explorer now draws thumbnails for {} and shows {} in its Preview pane (Alt+P).",
        list(&thumbnails),
        list(&previews)
    );
    if thumbnails.len() < MESH_EXTENSIONS.len() || previews.len() < MESH_EXTENSIONS.len() {
        told += " Another program already does so for the other types, and keeps them.";
    }
    Ok(told)
}

/// Tell COM which DLL implements the class `id`. Returns the id as the registry spells it.
fn add_class(id: u128, name: &str, dll: &Path) -> Result<String, String> {
    let id = addin::guid(id);
    let key = format!(r"{CLASSES}\CLSID\{id}");
    set_string(&key, None, name)?;
    set_string(
        &format!(r"{key}\InprocServer32"),
        None,
        &dll.display().to_string(),
    )?;
    set_string(
        &format!(r"{key}\InprocServer32"),
        Some("ThreadingModel"),
        "Apartment",
    )?;
    Ok(id)
}

/// Make `class` the handler of this kind for the mesh types that have no other. Returns them.
fn add_handler(kind: &str, class: &str) -> Result<Vec<&'static str>, String> {
    let mut ours = Vec::new();
    for ext in MESH_EXTENSIONS {
        let others = [format!(".{ext}"), format!(r"SystemFileAssociations\.{ext}")]
            .iter()
            .filter_map(|owner| {
                default_value(HKEY_CLASSES_ROOT, &format!(r"{owner}\ShellEx\{kind}"))
            })
            .any(|handler| !handler.eq_ignore_ascii_case(class));
        if !others {
            set_string(&handler_key(ext, kind), None, class)?;
            ours.push(*ext);
        }
    }
    Ok(ours)
}

fn handler_key(ext: &str, kind: &str) -> String {
    format!(r"{CLASSES}\.{ext}\ShellEx\{kind}")
}

pub fn uninstall() {
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let (thumbnail, preview) = (
        addin::guid(addin::THUMBNAIL_CLASS),
        addin::guid(addin::PREVIEW_CLASS),
    );
    let mut keys = vec![
        format!(r"{CLASSES}\{PROG_ID}"),
        format!(r"{CLASSES}\Applications\{exe_name}"),
        format!(r"{CLASSES}\CLSID\{thumbnail}"),
        format!(r"{CLASSES}\CLSID\{preview}"),
    ];
    for ext in MESH_EXTENSIONS {
        for (kind, class) in [(THUMBNAIL_HANDLER, &thumbnail), (PREVIEW_HANDLER, &preview)] {
            let key = handler_key(ext, kind);
            // Another program may have taken the type over since; then the key is its own.
            if default_value(HKEY_CURRENT_USER, &key).is_some_and(|c| c.eq_ignore_ascii_case(class))
            {
                keys.push(key);
            }
        }
    }
    let mut values = vec![(PREVIEW_LIST.to_string(), preview.as_str())];
    values.extend(
        EXTENSIONS
            .iter()
            .map(|ext| (format!(r"{CLASSES}\.{ext}\OpenWithProgids"), PROG_ID)),
    );

    let mut failures = Vec::new();
    let mut check = |what: String, status: u32| {
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            failures.push(format!("{what} (error {status})"));
        }
    };
    for key in keys {
        // SAFETY: NUL-terminated path under HKCU.
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&key).as_ptr()) };
        check(key, status);
    }
    for (key, value) in values {
        // SAFETY: NUL-terminated key path and value name under HKCU.
        let status = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(&key).as_ptr(), wide(value).as_ptr())
        };
        check(key, status);
    }
    notify_shell();
    if failures.is_empty() {
        win::message_box(
            &format!("{APP_NAME} is no longer listed under \"Open with\", and its thumbnails and previews are off."),
            false,
        );
    } else {
        win::message_box(
            &format!(
                "Some entries could not be removed:\n{}",
                failures.join("\n")
            ),
            true,
        );
    }
}

fn list(extensions: &[&str]) -> String {
    if extensions.is_empty() {
        return "no types".into();
    }
    extensions
        .iter()
        .map(|e| format!(".{e}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A key's default value, if it is a string that says something.
fn default_value(root: HKEY, key: &str) -> Option<String> {
    let mut text = [0u16; 512];
    let mut bytes = std::mem::size_of_val(&text) as u32;
    // SAFETY: NUL-terminated path; `bytes` says how large the buffer is.
    let status = unsafe {
        RegGetValueW(
            root,
            wide(key).as_ptr(),
            null(),
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let text = text
        .split(|&c| c == 0)
        .next()
        .filter(|t| status == ERROR_SUCCESS && !t.is_empty())?;
    Some(String::from_utf16_lossy(text))
}

fn set_string(key: &str, name: Option<&str>, value: &str) -> Result<(), String> {
    let data: Vec<u8> = wide(value).iter().flat_map(|c| c.to_le_bytes()).collect();
    set_value(key, name, REG_SZ, &data)
}

fn set_value(
    key: &str,
    name: Option<&str>,
    kind: REG_VALUE_TYPE,
    data: &[u8],
) -> Result<(), String> {
    let path = wide(key);
    let name = name.map(wide);
    let mut hkey: HKEY = null_mut();
    // SAFETY: the path is NUL-terminated, and `hkey` outlives the call.
    let mut status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut hkey,
            null_mut(),
        )
    };
    if status == ERROR_SUCCESS {
        let name = name.as_ref().map_or(null(), |n| n.as_ptr());
        // SAFETY: the key is open, the name is null or NUL-terminated, and `data` has the length
        // it is passed with.
        status = unsafe { RegSetValueExW(hkey, name, 0, kind, data.as_ptr(), data.len() as u32) };
        // SAFETY: opened above and not used again.
        unsafe { RegCloseKey(hkey) };
    }
    if status != ERROR_SUCCESS {
        return Err(format!(r"HKCU\{key}: error {status}"));
    }
    Ok(())
}

fn notify_shell() {
    // SAFETY: documented call with no item pointers for SHCNE_ASSOCCHANGED.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

//! The File Explorer add-in: a COM DLL with two classes, both drawing with the viewer's own code.
//!
//! - [`Thumbnail`] pictures a model for icons and the Details pane. Explorer hands it the
//!   file as a stream and runs it in a `dllhost.exe`.
//! - [`Preview`] shows a model you can turn and zoom in the Preview pane. It runs in
//!   `prevhost.exe`, which Windows gives fewer rights than Explorer.
//!
//! Neither runs inside Explorer, so a file that trips sculta up cannot take Explorer down.
//! Windows ends both hosts by itself once they have been idle for a while.
//!
//! Both classes are registered as apartment threaded: COM calls them on one thread that also
//! handles window messages, without which a pane freezes together with the window it sits in.
//! windows-rs lets objects be called from any thread unless they say `Agile = false`.
#![cfg(windows)]

use sculta_view::viewer::{self, Bounds, Pane};
use sculta_view::{addin, model, tasks, thumbnail};
use std::cell::{Cell, RefCell};
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::core::{
    implement, Error, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR,
};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, ERROR_ALREADY_INITIALIZED, E_FAIL, E_NOTIMPL,
    E_POINTER, E_UNEXPECTED, HWND, RECT, S_FALSE, S_OK,
};
use windows::Win32::Graphics::Gdi::{
    CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{
    IClassFactory, IClassFactory_Impl, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::System::Ole::{
    IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithFile, IInitializeWithFile_Impl, IInitializeWithStream,
    IInitializeWithStream_Impl,
};
use windows::Win32::UI::Shell::{
    IPreviewHandler, IPreviewHandlerFrame, IPreviewHandler_Impl, IThumbnailProvider,
    IThumbnailProvider_Impl, WTSAT_ARGB, WTS_ALPHATYPE,
};
use windows::Win32::UI::WindowsAndMessaging::MSG;

/// Live COM objects and server locks, each of which keeps this DLL loaded.
static IN_USE: AtomicUsize = AtomicUsize::new(0);

/// Counts as one use of the DLL for as long as it exists.
struct InUse;

impl InUse {
    fn new() -> Self {
        IN_USE.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        IN_USE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// COM asks here for the factory of one of the two classes.
///
/// # Safety
/// `class` and `iid` must point at GUIDs and `out` at space for a pointer, as COM promises.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if class.is_null() || iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked above; the caller passes space for a pointer.
    unsafe { *out = null_mut() };
    // SAFETY: checked above; the caller passes a GUID.
    let class = match unsafe { *class }.to_u128() {
        addin::THUMBNAIL_CLASS => Class::Thumbnail,
        addin::PREVIEW_CLASS => Class::Preview,
        _ => return CLASS_E_CLASSNOTAVAILABLE,
    };
    let factory = IUnknown::from(Factory {
        class,
        _in_use: InUse::new(),
    });
    // SAFETY: as above.
    unsafe { factory.query(iid, out) }
}

/// COM unloads the DLL only after this says it may.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if IN_USE.load(Ordering::SeqCst) > 0 || !tasks::all_ended() {
        return S_FALSE;
    }
    viewer::unregister_class();
    S_OK
}

enum Class {
    Thumbnail,
    Preview,
}

#[implement(IClassFactory, Agile = false)]
struct Factory {
    class: Class,
    _in_use: InUse,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked above; COM passes valid pointers.
        unsafe { *out = null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let object: IUnknown = match self.class {
            Class::Thumbnail => Thumbnail {
                stream: RefCell::default(),
                _in_use: InUse::new(),
            }
            .into(),
            Class::Preview => Preview::new().into(),
        };
        // SAFETY: as above.
        unsafe { object.query(iid, out).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            std::mem::forget(InUse::new());
        } else {
            drop(InUse);
        }
        Ok(())
    }
}

#[implement(IThumbnailProvider, IInitializeWithStream, Agile = false)]
struct Thumbnail {
    stream: RefCell<Option<IStream>>,
    _in_use: InUse,
}

impl IInitializeWithStream_Impl for Thumbnail_Impl {
    fn Initialize(&self, stream: Ref<IStream>, _mode: u32) -> Result<()> {
        let mut slot = self.stream.borrow_mut();
        if slot.is_some() {
            return Err(ERROR_ALREADY_INITIALIZED.into());
        }
        *slot = Some(stream.ok()?.clone());
        Ok(())
    }
}

impl IThumbnailProvider_Impl for Thumbnail_Impl {
    fn GetThumbnail(
        &self,
        size: u32,
        bitmap: *mut HBITMAP,
        alpha: *mut WTS_ALPHATYPE,
    ) -> Result<()> {
        if bitmap.is_null() || alpha.is_null() {
            return Err(E_POINTER.into());
        }
        let stream = self.stream.borrow().clone().ok_or(E_UNEXPECTED)?;
        let file = read(&stream)?;
        // On a thread of its own for the stack: loading a deeply nested file takes more than
        // the host's threads have. Joining it also turns a panic into an ordinary failure.
        let picture = std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(move || thumbnail::draw(&file, size as usize))
            .map_err(|e| Error::new(E_FAIL, e.to_string()))?
            .join()
            .map_err(|_| Error::new(E_FAIL, "sculta stopped unexpectedly"))?
            .map_err(|e| Error::new(E_FAIL, e))?;
        let picture = to_bitmap(&picture)?;
        // SAFETY: checked above; the caller takes ownership of the bitmap.
        unsafe { *bitmap = picture };
        // SAFETY: checked above.
        unsafe { *alpha = WTSAT_ARGB };
        Ok(())
    }
}

/// The whole stream, unless it is larger than sculta would accept anyway.
fn read(stream: &IStream) -> Result<Vec<u8>> {
    let mut about = STATSTG::default();
    // SAFETY: `about` outlives the call; NONAME leaves nothing in it to free.
    unsafe { stream.Stat(&mut about, STATFLAG_NONAME)? };
    if about.cbSize > model::MAX_FILE_BYTES {
        return Err(Error::new(E_FAIL, "the file is larger than sculta accepts"));
    }
    // SAFETY: plain COM call.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None)? };
    let mut file = vec![0u8; about.cbSize as usize];
    let mut filled = 0;
    while filled < file.len() {
        let rest = &mut file[filled..];
        let (buffer, size) = (rest.as_mut_ptr().cast(), rest.len().min(1 << 20) as u32);
        let mut got = 0;
        // SAFETY: `buffer` has room for `size` bytes; it and `got` outlive the call.
        unsafe { stream.Read(buffer, size, Some(&mut got)).ok()? };
        if got == 0 {
            break;
        }
        filled += got as usize;
    }
    file.truncate(filled);
    Ok(file)
}

fn to_bitmap(picture: &thumbnail::Picture) -> Result<HBITMAP> {
    let side = picture.size as i32;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            // Negative height: the top row comes first.
            biHeight: -side,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = null_mut();
    // SAFETY: `info` and `pixels` outlive the call.
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)? };
    // SAFETY: on success `pixels` points at side * side 32-bit pixels, exactly what `bgra` holds.
    unsafe {
        std::ptr::copy_nonoverlapping(picture.bgra.as_ptr(), pixels.cast(), picture.bgra.len());
    }
    Ok(bitmap)
}

/// Takes a path rather than a stream so that a `.gltf` can find the files it refers to.
#[implement(
    IPreviewHandler,
    IInitializeWithFile,
    IOleWindow,
    IObjectWithSite,
    Agile = false
)]
struct Preview {
    path: RefCell<Option<PathBuf>>,
    parent: Cell<HWND>,
    bounds: Cell<Bounds>,
    pane: RefCell<Option<Pane>>,
    site: RefCell<Option<IUnknown>>,
    _in_use: InUse,
}

impl Preview {
    fn new() -> Self {
        Self {
            path: RefCell::default(),
            parent: Cell::default(),
            bounds: Cell::default(),
            pane: RefCell::default(),
            site: RefCell::default(),
            _in_use: InUse::new(),
        }
    }

    /// Set aside the pane, if any. The cell is free again before the caller drops the pane,
    /// which runs window code.
    fn take_pane(&self) -> Option<Pane> {
        self.pane.borrow_mut().take()
    }

    fn set_bounds(&self, area: *const RECT) -> Result<()> {
        // SAFETY: COM passes null or a rectangle that is valid during the call.
        let r = unsafe { area.as_ref() }.ok_or(E_POINTER)?;
        self.bounds.set(Bounds {
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
        });
        Ok(())
    }
}

impl IInitializeWithFile_Impl for Preview_Impl {
    fn Initialize(&self, path: &PCWSTR, _mode: u32) -> Result<()> {
        if path.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM passes a NUL-terminated string.
        let path = PathBuf::from(OsString::from_wide(unsafe { path.as_wide() }));
        *self.path.borrow_mut() = Some(path);
        Ok(())
    }
}

impl IPreviewHandler_Impl for Preview_Impl {
    fn SetWindow(&self, parent: HWND, area: *const RECT) -> Result<()> {
        self.set_bounds(area)?;
        self.parent.set(parent);
        if let Some(pane) = &*self.pane.borrow() {
            pane.set_parent(parent.0 as isize);
            pane.set_bounds(self.bounds.get());
        }
        Ok(())
    }

    fn SetRect(&self, area: *const RECT) -> Result<()> {
        self.set_bounds(area)?;
        if let Some(pane) = &*self.pane.borrow() {
            pane.set_bounds(self.bounds.get());
        }
        Ok(())
    }

    /// Starts loading and returns at once. The pane itself says so if the file cannot be shown.
    fn DoPreview(&self) -> Result<()> {
        drop(self.take_pane());
        let path = self.path.borrow().clone().ok_or(E_UNEXPECTED)?;
        let parent = self.parent.get().0 as isize;
        let pane = Pane::open(parent, self.bounds.get(), &path).ok_or_else(Error::from_thread)?;
        *self.pane.borrow_mut() = Some(pane);
        Ok(())
    }

    fn Unload(&self) -> Result<()> {
        drop(self.take_pane());
        self.path.borrow_mut().take();
        Ok(())
    }

    fn SetFocus(&self) -> Result<()> {
        match &*self.pane.borrow() {
            Some(pane) => {
                pane.focus();
                Ok(())
            }
            None => Err(S_FALSE.into()),
        }
    }

    fn QueryFocus(&self) -> Result<HWND> {
        // SAFETY: plain call.
        let focus = unsafe { GetFocus() };
        if focus.is_invalid() {
            return Err(Error::from_thread());
        }
        Ok(focus)
    }

    /// Keys the pane has no use for, such as Tab, go back to Explorer.
    fn TranslateAccelerator(&self, message: *const MSG) -> Result<()> {
        let frame = self
            .site
            .borrow()
            .as_ref()
            .and_then(|s| s.cast::<IPreviewHandlerFrame>().ok());
        match frame {
            // SAFETY: passes the host's own message back to it.
            Some(frame) => unsafe { frame.TranslateAccelerator(message) },
            None => Err(S_FALSE.into()),
        }
    }
}

impl IOleWindow_Impl for Preview_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(self.parent.get())
    }

    fn ContextSensitiveHelp(&self, _enter: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IObjectWithSite_Impl for Preview_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        let old = self.site.replace(site.cloned());
        drop(old);
        Ok(())
    }

    fn GetSite(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked above; COM passes valid pointers.
        unsafe { *out = null_mut() };
        let site = self.site.borrow().clone().ok_or(E_FAIL)?;
        // SAFETY: as above.
        unsafe { site.query(iid, out).ok() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::IAgileObject;

    /// An object that claims otherwise gets its pane on a thread that never handles messages.
    #[test]
    fn nothing_may_be_called_from_just_any_thread() {
        for class in [addin::THUMBNAIL_CLASS, addin::PREVIEW_CLASS] {
            let mut raw = null_mut();
            // SAFETY: every pointer is valid.
            unsafe { DllGetClassObject(&GUID::from_u128(class), &IClassFactory::IID, &mut raw) }
                .unwrap();
            // SAFETY: the call above succeeded, so this is a factory, and it is ours to release.
            let factory = unsafe { IClassFactory::from_raw(raw) };
            // SAFETY: plain COM call.
            let object: IUnknown = unsafe { factory.CreateInstance(None::<&IUnknown>) }.unwrap();
            assert!(factory.cast::<IAgileObject>().is_err());
            assert!(object.cast::<IAgileObject>().is_err());
        }
    }
}

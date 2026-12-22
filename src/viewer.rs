//! The model view: a window that shows one model and lets you turn and zoom it. It is either
//! the viewer's own window ([`run`]) or a pane inside another program's window, such as
//! Explorer's Preview pane ([`Pane`]).
//!
//! The window thread only handles input and draws finished frames. Loading, decimation
//! and rendering run on background threads and mail their results back, so the window
//! stays responsive however heavy the model is. While the view moves, a "fast" worker
//! renders (if the model is large, a decimated copy, and if frames run slow, at reduced
//! resolution). Once input pauses, a "full" worker renders the full model at full
//! resolution.

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "Win32 calls come in sequences, such as one paint, that share a safety argument"
)]

use crate::camera::Orbit;
use crate::model::{self, Model};
use crate::png::Image;
use crate::render::{Frame, Job, Worker};
use crate::tasks;
use crate::win::{self, wide, APP_NAME};
use sculta_core::PolyMesh;
use std::cell::RefCell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    InvalidateRect, ScreenToClient, SelectObject, SetBkMode, SetBrushOrgEx, SetStretchBltMode,
    SetTextColor, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, COLORONCOLOR, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT,
    DT_CENTER, DT_NOPREFIX, DT_WORDBREAK, FF_SWISS, FW_NORMAL, HALFTONE, HDC, HFONT,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_ADD, VK_DOWN, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_OEM_MINUS, VK_OEM_PLUS, VK_R, VK_RIGHT, VK_SUBTRACT, VK_UP,
};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetParent, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TranslateMessage, UnregisterClassW, CS_DBLCLKS, CW_USEDEFAULT, GWLP_USERDATA, GWL_STYLE,
    IDC_ARROW, MINMAXINFO, MSG, SIZE_MINIMIZED, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOWDEFAULT, SW_SHOWNA, WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_NOPARENTNOTIFY, WS_OVERLAPPEDWINDOW,
};

/// The window's mailbox has something in it.
const WM_MAIL: u32 = WM_APP + 1;

const IDLE_TIMER: usize = 1;
/// Input pause after which the full-detail frame is drawn.
const IDLE_MS: u32 = 140;

/// Above this many triangles, a decimated copy stands in while the view moves.
const SIMPLIFY_ABOVE: usize = 30_000;
const SIMPLIFY_TO: usize = 12_000;

/// Frame time the moving view aims for; slower frames lower the resolution.
const TARGET_MS: f64 = 30.0;
const MIN_SCALE: f64 = 0.35;
/// sculta's renderer draws at most 2048 pixels each way; larger windows are stretched.
const MAX_RENDER: f64 = 2048.0;

/// Rotation for a drag across the full window height.
const DRAG_TURN: f64 = 1.5 * std::f64::consts::PI;
const KEY_TURN_DEG: f64 = 15.0;
const WHEEL_ZOOM: f64 = 0.85;
const KEY_ZOOM: f64 = 0.8;

/// The top of sculta's studio gradient, so message screens match rendered frames.
const BACKGROUND: u32 = rgb(246, 248, 252);
const INK: u32 = rgb(74, 82, 98);

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// What the background threads report to the window.
enum Mail {
    Loaded(Result<Model, String>),
    Simplified(Option<PolyMesh>),
    Fast(Frame),
    Full(Frame),
}

/// Hands results to the window's thread. They wait in the queue rather than in the message
/// itself, so anything finished after the window closed is freed along with the queue.
#[derive(Clone)]
struct Mailbox {
    window: isize,
    queue: Arc<Mutex<Vec<Mail>>>,
}

impl Mailbox {
    fn send(&self, mail: Mail) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(mail);
        // SAFETY: a plain post, which just fails if the window is gone.
        unsafe { PostMessageW(self.window as HWND, WM_MAIL, 0, 0) };
    }

    fn take(&self) -> Vec<Mail> {
        std::mem::take(&mut *self.queue.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

enum Status {
    Loading,
    Failed(String),
    Ready,
}

struct Shown {
    view: u64,
    full_quality: bool,
    image: Image,
}

struct Viewer {
    hwnd: HWND,
    name: String,
    mail: Mailbox,
    status: Status,
    model: Option<Model>,
    /// Decimated stand-in for large models, once ready.
    simple: Option<Arc<PolyMesh>>,
    /// A stand-in is due once the first frame is up (not before: the two jobs' peaks would add).
    simplify_due: bool,
    orbit: Option<Orbit>,
    /// The view has not been moved since it was fitted to the window, so it stays fitted when
    /// the window's size changes.
    fitted: bool,
    client: (i32, i32),
    /// Bumped on every camera or size change; frames carry the value they were made for.
    view: u64,
    full_requested: Option<u64>,
    shown: Option<Shown>,
    /// Resolution factor for frames drawn while the view moves.
    scale: f64,
    drag: Option<(i32, i32)>,
    fast: Worker,
    full: Worker,
}

/// Run `f` on the window's state. Returns `None` if there is no state yet, or if this is
/// a nested call made while the state is already in use (then the caller falls back).
fn with_viewer<R>(hwnd: HWND, f: impl FnOnce(&mut Viewer) -> R) -> Option<R> {
    // SAFETY: the value is null or the pointer `start` stored, which stays valid until
    // WM_NCDESTROY clears it. Only the window's own thread gets here.
    let state =
        unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Viewer>).as_ref()? };
    let mut viewer = state.try_borrow_mut().ok()?;
    Some(f(&mut viewer))
}

/// Open `path` in a window of its own, in a new process.
pub fn open_in_new_window(path: &Path) {
    let spawned =
        std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(path).spawn());
    if let Err(e) = spawned {
        win::message_box(&format!("Couldn't open {}:\n{e}", path.display()), true);
    }
}

/// Show `path` in a window until it is closed.
pub fn run(path: &Path) {
    let hwnd = create_window(&format!("{} \u{2014} {APP_NAME}", file_name(path)));
    if hwnd.is_null() {
        win::message_box("Couldn't create a window.", true);
        return;
    }
    start(hwnd, path, model::load);
    let mut msg = MSG::default();
    // SAFETY: the documented message loop, on the thread the window belongs to; `msg` outlives
    // every call it is passed to.
    unsafe {
        DragAcceptFiles(hwnd, 1);
        ShowWindow(hwnd, SW_SHOWDEFAULT);
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Where a pane sits in its parent window, in pixels.
#[derive(Clone, Copy, Default)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The model view as a child of another window, which may belong to another process. It
/// closes when dropped. Create, use and drop it on one thread, one that handles messages.
pub struct Pane(HWND);

impl Pane {
    /// Show the mesh file `path` in the window with handle `parent`. Scripts are not run here:
    /// a preview starts by itself, and merely selecting a file should not run code.
    pub fn open(parent: isize, bounds: Bounds, path: &Path) -> Option<Self> {
        let class = register_class();
        // SAFETY: the class name outlives the call, which just fails if `parent` is no window.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                class.as_ptr(),
                null(),
                WS_CHILD | WS_CLIPSIBLINGS,
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                parent as HWND,
                null_mut(),
                own_module(),
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        start(hwnd, path, model::load_mesh);
        // SAFETY: shows this thread's live window.
        unsafe { ShowWindow(hwnd, SW_SHOWNA) };
        Some(Self(hwnd))
    }

    pub fn set_parent(&self, parent: isize) {
        // SAFETY: moves this thread's live window; fails harmlessly if `parent` is gone.
        unsafe { SetParent(self.0, parent as HWND) };
    }

    pub fn set_bounds(&self, to: Bounds) {
        let flags = SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: moves this thread's live window.
        unsafe { SetWindowPos(self.0, null_mut(), to.x, to.y, to.width, to.height, flags) };
    }

    pub fn focus(&self) {
        // SAFETY: plain call on this thread's live window.
        unsafe { SetFocus(self.0) };
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        // SAFETY: the window belongs to this thread; WM_NCDESTROY frees its state.
        unsafe { DestroyWindow(self.0) };
    }
}

/// Forget the window class. A DLL has to do this before it is unloaded, because the class
/// points at this module's code.
pub fn unregister_class() {
    // SAFETY: fails harmlessly if the class is not registered or still in use.
    unsafe { UnregisterClassW(wide(CLASS).as_ptr(), own_module()) };
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Give a new window its state and start reading `path` into it.
fn start(hwnd: HWND, path: &Path, load: fn(&Path) -> Result<Model, String>) {
    let mail = Mailbox {
        window: hwnd as isize,
        queue: Arc::default(),
    };
    let (to_load, to_fast, to_full) = (mail.clone(), mail.clone(), mail.clone());
    let file = path.to_path_buf();
    let loader = tasks::spawn("load", 16 << 20, move || {
        let loaded = catch_unwind(AssertUnwindSafe(|| load(&file)))
            .unwrap_or_else(|_| Err("sculta stopped unexpectedly while reading the file".into()));
        to_load.send(Mail::Loaded(loaded));
    });
    let mut rect = RECT::default();
    // SAFETY: `rect` outlives the call.
    unsafe { GetClientRect(hwnd, &mut rect) };
    let viewer = Viewer {
        hwnd,
        name: file_name(path),
        mail,
        status: match loader {
            Ok(()) => Status::Loading,
            Err(e) => Status::Failed(e.to_string()),
        },
        model: None,
        simple: None,
        simplify_due: false,
        orbit: None,
        fitted: false,
        client: (rect.right, rect.bottom),
        view: 0,
        full_requested: None,
        shown: None,
        scale: 1.0,
        drag: None,
        fast: Worker::new(move |frame| to_fast.send(Mail::Fast(frame))),
        full: Worker::new(move |frame| to_full.send(Mail::Full(frame))),
    };
    let state = Box::into_raw(Box::new(RefCell::new(viewer)));
    // SAFETY: the window owns `state` from here on; WM_NCDESTROY takes it back.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
}

const CLASS: &str = "ScultaView";

/// Register the window class and return its name. Registering it again changes nothing.
fn register_class() -> Vec<u16> {
    let class = wide(CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(wndproc),
        hInstance: own_module(),
        // SAFETY: a cursor of the system's own, which belongs to no module.
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    // SAFETY: `wc` and the class name it points at outlive the call.
    unsafe { RegisterClassExW(&wc) };
    class
}

/// The module this code is in: the viewer's executable or the add-in's DLL.
fn own_module() -> HINSTANCE {
    let mut module = null_mut();
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    // SAFETY: with FROM_ADDRESS the "name" is any address inside the wanted module.
    unsafe { GetModuleHandleExW(flags, wndproc as *const () as *const u16, &mut module) };
    module
}

fn create_window(title: &str) -> HWND {
    // 960 x 720 at 100% scaling, shrunk to fit small screens.
    // SAFETY: plain call.
    let dpi = unsafe { GetDpiForSystem() };
    let mut work = RECT {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 960,
    };
    // SAFETY: SPI_GETWORKAREA fills in a RECT, and `work` is one.
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0) };
    let scaling = f64::from(dpi) / 96.0;
    let (mut w, mut h) = (960.0 * scaling, 720.0 * scaling);
    let fit = (0.85 * f64::from(work.right - work.left) / w)
        .min(0.85 * f64::from(work.bottom - work.top) / h)
        .min(1.0);
    w *= fit;
    h *= fit;
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: w as i32,
        bottom: h as i32,
    };
    // SAFETY: `frame` outlives the call.
    unsafe { AdjustWindowRectExForDpi(&mut frame, WS_OVERLAPPEDWINDOW, 0, 0, dpi) };

    let (class, title) = (register_class(), wide(title));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            frame.right - frame.left,
            frame.bottom - frame.top,
            null_mut(),
            null_mut(),
            own_module(),
            null(),
        )
    }
}

fn make_font(dpi: u32) -> HFONT {
    let face = wide("Segoe UI");
    // SAFETY: plain GDI call with a NUL-terminated face name.
    unsafe {
        CreateFontW(
            -(11 * dpi as i32 / 72),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            u32::from(DEFAULT_PITCH | FF_SWISS),
            face.as_ptr(),
        )
    }
}

/// Signed client coordinates packed in an LPARAM.
fn point(lp: LPARAM) -> (i32, i32) {
    (
        i32::from(lp as u16 as i16),
        i32::from((lp >> 16) as u16 as i16),
    )
}

/// Whether this is a pane in someone else's window rather than the viewer's own window.
fn is_pane(hwnd: HWND) -> bool {
    // SAFETY: plain query, which returns 0 for a window that is gone.
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CHILD != 0 }
}

/// # Safety
/// For Windows to call, on the window's own thread and with what it documents for each message.
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: `hwnd` is this thread's live window. Where a message passes a pointer, Windows
    // vouches for what it points at, as noted there.
    unsafe {
        match msg {
            // Every pixel is painted in WM_PAINT; erasing first would only flicker.
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                if with_viewer(hwnd, |v| v.paint()).is_none() {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                0
            }
            WM_SIZE => {
                if wp != SIZE_MINIMIZED as usize {
                    let (w, h) = (lp as u32 & 0xFFFF, (lp as u32 >> 16) & 0xFFFF);
                    with_viewer(hwnd, |v| v.resized(w as i32, h as i32));
                }
                0
            }
            WM_LBUTTONDOWN => {
                let (x, y) = point(lp);
                with_viewer(hwnd, |v| v.drag = Some((x, y)));
                SetCapture(hwnd);
                if is_pane(hwnd) {
                    // Clicking a child window does not focus it by itself; the keys need it.
                    SetFocus(hwnd);
                }
                0
            }
            WM_MOUSEMOVE => {
                let (x, y) = point(lp);
                with_viewer(hwnd, |v| v.drag_to(x, y));
                0
            }
            WM_LBUTTONUP => {
                with_viewer(hwnd, |v| v.drag = None);
                ReleaseCapture();
                0
            }
            WM_CAPTURECHANGED => {
                with_viewer(hwnd, |v| v.drag = None);
                0
            }
            WM_LBUTTONDBLCLK => {
                with_viewer(hwnd, Viewer::reset);
                0
            }
            WM_MOUSEWHEEL => {
                let delta = (wp >> 16) as u16 as i16;
                let (x, y) = point(lp);
                let mut p = POINT { x, y };
                ScreenToClient(hwnd, &mut p);
                with_viewer(hwnd, |v| v.wheel(delta, p.x, p.y));
                0
            }
            WM_KEYDOWN => {
                if wp as u16 != VK_ESCAPE {
                    with_viewer(hwnd, |v| v.key(wp as u16));
                } else if !is_pane(hwnd) {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                0
            }
            WM_TIMER if wp == IDLE_TIMER => {
                KillTimer(hwnd, IDLE_TIMER);
                with_viewer(hwnd, Viewer::request_full);
                0
            }
            WM_MAIL => {
                with_viewer(hwnd, |v| {
                    for mail in v.mail.take() {
                        v.receive(mail);
                    }
                });
                0
            }
            WM_DROPFILES => {
                open_dropped(wp as HDROP);
                0
            }
            WM_DPICHANGED => {
                // LPARAM points at the suggested window rectangle.
                let r = *(lp as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                InvalidateRect(hwnd, null(), 0);
                0
            }
            WM_GETMINMAXINFO => {
                // LPARAM points at a MINMAXINFO that the system owns.
                let info = &mut *(lp as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                info.ptMinTrackSize = POINT {
                    x: 240 * dpi / 96,
                    y: 180 * dpi / 96,
                };
                0
            }
            WM_DESTROY => {
                // A pane's message loop belongs to its host and must keep running.
                if !is_pane(hwnd) {
                    PostQuitMessage(0);
                }
                0
            }
            WM_NCDESTROY => {
                let state = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<Viewer>;
                if !state.is_null() {
                    // `start` made this box, and this is the window's last message.
                    drop(Box::from_raw(state));
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Each file dropped on a window opens in a window of its own.
///
/// # Safety
/// `drop` must come from a WM_DROPFILES message and is used up here.
unsafe fn open_dropped(drop: HDROP) {
    // SAFETY: the caller vouches for `drop`; the buffer has the length it is passed with.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        for i in 0..count {
            let len = DragQueryFileW(drop, i, null_mut(), 0) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
            buf.truncate(len);
            open_in_new_window(Path::new(&OsString::from_wide(&buf)));
        }
        DragFinish(drop);
    }
}

impl Viewer {
    fn aspect(&self) -> f64 {
        f64::from(self.client.0.max(1)) / f64::from(self.client.1.max(1))
    }

    fn invalidate(&self) {
        // SAFETY: the handle belongs to this thread's live window.
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    fn receive(&mut self, mail: Mail) {
        match mail {
            Mail::Loaded(loaded) => self.loaded(loaded),
            Mail::Simplified(simple) => self.simple = simple.map(Arc::new),
            Mail::Fast(frame) => {
                // Trade resolution for speed while moving, and win it back when there is room.
                if frame.millis > TARGET_MS * 1.25 {
                    self.scale =
                        (self.scale * (TARGET_MS / frame.millis).sqrt().max(0.7)).max(MIN_SCALE);
                } else if frame.millis < TARGET_MS * 0.6 {
                    self.scale = (self.scale * 1.1).min(1.0);
                }
                self.show(frame);
            }
            Mail::Full(frame) => self.show(frame),
        }
    }

    fn loaded(&mut self, loaded: Result<Model, String>) {
        let model = match loaded {
            Ok(model) => model,
            Err(e) => {
                self.status = Status::Failed(e);
                self.invalidate();
                return;
            }
        };
        self.simplify_due = model.triangles > SIMPLIFY_ABOVE;
        self.model = Some(model);
        self.fit();
        self.status = Status::Ready;
        self.view += 1;
        self.request_full();
    }

    /// Frame the whole model from the opening direction.
    fn fit(&mut self) {
        if let Some(model) = &self.model {
            self.orbit = Some(Orbit::framed(model.min, model.max, self.aspect()));
            self.fitted = true;
        }
    }

    /// The camera or the window size changed: draw a quick frame now and a full one
    /// once input pauses.
    fn changed(&mut self) {
        if self.orbit.is_none() {
            return;
        }
        self.view += 1;
        self.request_fast();
        // SAFETY: (re)arms a timer on this thread's live window.
        unsafe { SetTimer(self.hwnd, IDLE_TIMER, IDLE_MS, None) };
    }

    /// Render size for `scale`, capped to what sculta's renderer accepts.
    fn render_size(&self, scale: f64) -> (usize, usize) {
        let w = (f64::from(self.client.0.max(1)) * scale).round().max(1.0);
        let h = (f64::from(self.client.1.max(1)) * scale).round().max(1.0);
        let fit = (MAX_RENDER / w).min(MAX_RENDER / h).min(1.0);
        (((w * fit) as usize).max(1), ((h * fit) as usize).max(1))
    }

    fn request_fast(&mut self) {
        let (Some(model), Some(orbit)) = (&self.model, &self.orbit) else {
            return;
        };
        let (mesh, simplified) = match &self.simple {
            Some(simple) if model.triangles > SIMPLIFY_ABOVE => (Arc::clone(simple), true),
            _ => (Arc::clone(&model.mesh), false),
        };
        let (w, h) = self.render_size(self.scale);
        let full_quality = !simplified && (w, h) == self.render_size(1.0);
        let job = Job {
            view: self.view,
            camera: orbit.camera(w, h),
            mesh,
            full_quality,
        };
        if full_quality {
            self.full_requested = Some(self.view);
        }
        self.fast.submit(job);
    }

    fn request_full(&mut self) {
        if self.full_requested == Some(self.view) {
            return;
        }
        let (Some(model), Some(orbit)) = (&self.model, &self.orbit) else {
            return;
        };
        let (w, h) = self.render_size(1.0);
        let job = Job {
            view: self.view,
            camera: orbit.camera(w, h),
            mesh: Arc::clone(&model.mesh),
            full_quality: true,
        };
        self.full_requested = Some(self.view);
        self.full.submit(job);
    }

    fn show(&mut self, frame: Frame) {
        let image = match frame.image {
            Ok(image) => image,
            Err(e) => {
                if self.shown.is_none() {
                    self.status = Status::Failed(format!("sculta couldn't draw it: {e}"));
                    self.invalidate();
                }
                return;
            }
        };
        // Never go back to an older view, nor from a full frame to a quick one of the same view.
        let newer = self.shown.as_ref().is_none_or(|s| {
            frame.view > s.view || (frame.view == s.view && frame.full_quality && !s.full_quality)
        });
        if newer {
            self.shown = Some(Shown {
                view: frame.view,
                full_quality: frame.full_quality,
                image,
            });
            self.invalidate();
        }
        if self.simplify_due {
            self.simplify_due = false;
            self.start_simplify();
        }
    }

    /// Decimate a stand-in for moving views on a background thread.
    fn start_simplify(&self) {
        let Some(model) = &self.model else {
            return;
        };
        let (mesh, mail) = (Arc::clone(&model.mesh), self.mail.clone());
        // Without a thread to make it, large models just move a little less smoothly.
        let _ = tasks::spawn("simplify", 8 << 20, move || {
            let simple = catch_unwind(AssertUnwindSafe(|| model::simplify(&mesh, SIMPLIFY_TO)))
                .ok()
                .flatten();
            mail.send(Mail::Simplified(simple));
        });
    }

    fn resized(&mut self, w: i32, h: i32) {
        if w <= 0 || h <= 0 || (w, h) == self.client {
            return;
        }
        self.client = (w, h);
        if self.fitted {
            self.fit();
        }
        self.changed();
        self.invalidate();
    }

    fn reset(&mut self) {
        self.fit();
        self.changed();
    }

    /// Move the camera with `f`, which gets the orbit and the window's aspect ratio.
    fn steer(&mut self, f: impl FnOnce(&mut Orbit, f64)) {
        let aspect = self.aspect();
        if let Some(orbit) = &mut self.orbit {
            f(orbit, aspect);
            self.fitted = false;
            self.changed();
        }
    }

    fn drag_to(&mut self, x: i32, y: i32) {
        let Some((px, py)) = self.drag else {
            return;
        };
        if (x, y) == (px, py) {
            return;
        }
        self.drag = Some((x, y));
        let per_pixel = DRAG_TURN / f64::from(self.client.1.max(1));
        // Grab-and-turn: dragging right spins the model right, dragging down tips its top
        // toward you.
        self.steer(|orbit, _| {
            orbit.rotate(
                -f64::from(x - px) * per_pixel,
                f64::from(y - py) * per_pixel,
            );
        });
    }

    fn wheel(&mut self, delta: i16, x: i32, y: i32) {
        let (w, h) = (
            f64::from(self.client.0.max(1)),
            f64::from(self.client.1.max(1)),
        );
        let ndc = [
            (2.0 * (f64::from(x) + 0.5) / w - 1.0).clamp(-1.0, 1.0),
            (1.0 - 2.0 * (f64::from(y) + 0.5) / h).clamp(-1.0, 1.0),
        ];
        self.steer(|orbit, aspect| {
            orbit.zoom(WHEEL_ZOOM.powf(f64::from(delta) / 120.0), ndc, aspect)
        });
    }

    fn key(&mut self, vk: u16) {
        let step = KEY_TURN_DEG.to_radians();
        match vk {
            VK_HOME | VK_R => self.reset(),
            VK_LEFT => self.steer(|orbit, _| orbit.rotate(step, 0.0)),
            VK_RIGHT => self.steer(|orbit, _| orbit.rotate(-step, 0.0)),
            VK_UP => self.steer(|orbit, _| orbit.rotate(0.0, step)),
            VK_DOWN => self.steer(|orbit, _| orbit.rotate(0.0, -step)),
            VK_ADD | VK_OEM_PLUS => {
                self.steer(|orbit, aspect| orbit.zoom(KEY_ZOOM, [0.0; 2], aspect))
            }
            VK_SUBTRACT | VK_OEM_MINUS => {
                self.steer(|orbit, aspect| orbit.zoom(1.0 / KEY_ZOOM, [0.0; 2], aspect));
            }
            _ => {}
        }
    }

    fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: starts painting this thread's live window; `ps` outlives the call.
        let hdc = unsafe { BeginPaint(self.hwnd, &mut ps) };
        match (&self.status, &self.shown) {
            (Status::Ready, Some(shown)) => self.blit(hdc, &shown.image),
            (Status::Failed(e), _) => {
                self.message(hdc, &format!("Couldn't open {}\n\n{e}", self.name))
            }
            _ => self.message(hdc, &format!("Loading {}\u{2026}", self.name)),
        }
        // SAFETY: the end of the paint begun above.
        unsafe { EndPaint(self.hwnd, &ps) };
    }

    fn blit(&self, hdc: HDC, image: &Image) {
        let header = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: image.width as i32,
            // Negative height: rows run top to bottom, as decoded.
            biHeight: -(image.height as i32),
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB,
            ..Default::default()
        };
        let info = BITMAPINFO {
            bmiHeader: header,
            ..Default::default()
        };
        let (w, h) = self.client;
        let exact = image.width as i32 == w && image.height as i32 == h;
        // SAFETY: `hdc` is the paint in progress; `info` describes `pixels`, and both outlive the
        // call that reads them.
        unsafe {
            SetStretchBltMode(hdc, if exact { COLORONCOLOR } else { HALFTONE });
            SetBrushOrgEx(hdc, 0, 0, null_mut());
            StretchDIBits(
                hdc,
                0,
                0,
                w,
                h,
                0,
                0,
                image.width as i32,
                image.height as i32,
                image.pixels.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }

    fn message(&self, hdc: HDC, text: &str) {
        let (w, h) = self.client;
        let all = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let margin = w / 12;
        let mut area = RECT {
            left: margin,
            top: 0,
            right: w - margin,
            bottom: h,
        };
        let mut measured = area;
        let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
        let text = wide(text);
        // SAFETY: `hdc` is the paint in progress; the text is NUL-terminated and outlives the
        // calls that read it; brush and font are made here and deleted once unused.
        unsafe {
            let brush = CreateSolidBrush(BACKGROUND);
            FillRect(hdc, &all, brush);
            DeleteObject(brush);
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, INK);
            let font = make_font(GetDpiForWindow(self.hwnd));
            let old = SelectObject(hdc, font);
            DrawTextW(hdc, text.as_ptr(), -1, &mut measured, flags | DT_CALCRECT);
            let tall = measured.bottom - measured.top;
            area.top = ((h - tall) / 2).max(0);
            area.bottom = area.top + tall;
            DrawTextW(hdc, text.as_ptr(), -1, &mut area, flags);
            SelectObject(hdc, old);
            DeleteObject(font);
        }
    }
}

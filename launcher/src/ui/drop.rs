// ------------ Dropped Files ------------
// The drop target a window registers so files dragged in from Explorer reach its views as `Event::Files`: files held
// over the window, then dropped or taken away. Run as administrator, a window takes only the drop, as a message.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW, WM_COPYDATA, WM_DROPFILES};
use windows_core::{implement, Ref, Result};

use crate::event::Event;
use crate::surface::{self, WindowEvent};
use crate::thread::{Message, Poster, Ui};
use crate::window::{self, WindowId};

const EVERY_FILE: u32 = u32::MAX;
const WM_COPYGLOBALDATA: u32 = 0x0049;

// ------------ Registering ------------
// OLE is started once on the UI thread, and each window holds at most one target. A window lets its target go
// before it closes, and every target goes when the thread ends.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Ole,
    Messages,
}

#[derive(Default)]
struct Targets {
    started: Option<bool>,
    held: Vec<(WindowId, isize, Route)>,
}

// Registers a window as a drop target, starting OLE once on first use and doing nothing twice.
pub(crate) fn register(ui: &mut Ui, window: WindowId) {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return;
    };
    if ui.slot::<Targets>().held.iter().any(|(held, ..)| *held == window) {
        return;
    }
    if elevated() {
        accept_messages(ui, window, hwnd);
        return;
    }
    let poster = ui.poster();
    let targets = ui.slot::<Targets>();
    let started = *targets.started.get_or_insert_with(|| match unsafe { OleInitialize(None) } {
        Ok(()) => true,
        Err(error) => {
            log::error!("OLE could not be started on the native UI thread, so files cannot be dropped: {error}");
            false
        }
    });
    if !started {
        return;
    }
    let (paths, last) = (RefCell::new(Vec::new()), Cell::new(None));
    let target: IDropTarget = Target { poster, window, hwnd, paths, last }.into();
    match unsafe { RegisterDragDrop(HWND(hwnd as _), &target) } {
        Ok(()) => targets.held.push((window, hwnd, Route::Ole)),
        Err(error) => log::error!("A native window could not take dropped files: {error}"),
    }
    ui.on_quit(revoke_all);
}

// Lets a window's drop target go before the window closes.
pub(crate) fn revoke(ui: &mut Ui, window: WindowId) {
    let targets = ui.slot::<Targets>();
    let Some(at) = targets.held.iter().position(|(held, ..)| *held == window) else {
        return;
    };
    let (_, hwnd, route) = targets.held.remove(at);
    let_go(hwnd, route);
}

// Lets every window's drop target go when the UI thread ends.
fn revoke_all(ui: &mut Ui) {
    for (_, hwnd, route) in std::mem::take(&mut ui.slot::<Targets>().held) {
        let_go(hwnd, route);
    }
}

// Stops a window taking drops the way it took them.
fn let_go(hwnd: isize, route: Route) {
    match route {
        Route::Ole => {
            let _ = unsafe { RevokeDragDrop(HWND(hwnd as _)) };
        }
        Route::Messages => unsafe { DragAcceptFiles(HWND(hwnd as _), false) },
    }
}

// ------------ Run As Administrator ------------
// Explorer's OLE drags never reach a window run as administrator, so such a window takes the older drop message,
// let in from lower integrity. Nothing tells the views while files are held over the window, only when they land.

// Tells whether this process runs as administrator, worked out once.
fn elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0u32;
        let read = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        let _ = CloseHandle(token);
        read.is_ok() && elevation.TokenIsElevated != 0
    })
}

// Has a window take dropped files as messages, letting the drop's messages in from programs not run as administrator.
fn accept_messages(ui: &mut Ui, window: WindowId, hwnd: isize) {
    for message in [WM_DROPFILES, WM_COPYDATA, WM_COPYGLOBALDATA] {
        if let Err(error) = unsafe { ChangeWindowMessageFilterEx(HWND(hwnd as _), message, MSGFLT_ALLOW, None) } {
            log::warn!("A window run as administrator may miss files dropped from Explorer: {error}");
        }
    }
    unsafe { DragAcceptFiles(HWND(hwnd as _), true) };
    ui.slot::<Targets>().held.push((window, hwnd, Route::Messages));
    ui.on_message(dropped);
    ui.on_quit(revoke_all);
}

// Tells the views of the window a drop message landed on that files were dropped, then frees the drop.
fn dropped(ui: &mut Ui, message: &Message) {
    if message.id != WM_DROPFILES {
        return;
    }
    let drop = HDROP(message.wparam as *mut c_void);
    let paths = drop_paths(drop);
    let mut at = POINT::default();
    let _ = unsafe { DragQueryPoint(drop, &mut at) };
    unsafe { DragFinish(drop) };
    let held =
        ui.slot::<Targets>().held.iter().find(|(_, hwnd, route)| *hwnd == message.hwnd && *route == Route::Messages);
    let Some(&(window, ..)) = held else {
        return;
    };
    let scale = window::scale(ui, window).max(f32::MIN_POSITIVE);
    let (x, y) = (at.x as f32 / scale, at.y as f32 / scale);
    surface::deliver(ui, window, WindowEvent::Input(Event::Files { over: false, paths, x, y }));
    ui.mark();
}

// ------------ The Target ------------
// What OLE calls while files are dragged over the window: the paths are read once when they come in, the copy
// effect is offered only while there are paths, and the place is the window's client point in physical px.

#[implement(IDropTarget)]
struct Target {
    poster: Poster,
    window: WindowId,
    hwnd: isize,
    paths: RefCell<Vec<PathBuf>>,
    last: Cell<Option<(i32, i32)>>,
}

impl Target {
    // Posts a files event to the window's views at the client point in CSS px.
    fn tell(&self, over: bool, paths: Vec<PathBuf>, point: Option<&POINTL>) {
        let mut at = point.map_or(POINT::default(), |point| POINT { x: point.x, y: point.y });
        if point.is_some() {
            let _ = unsafe { ScreenToClient(HWND(self.hwnd as _), &mut at) };
        }
        let window = self.window;
        self.poster.post(move |ui| {
            let scale = window::scale(ui, window).max(f32::MIN_POSITIVE);
            let (x, y) = (at.x as f32 / scale, at.y as f32 / scale);
            surface::deliver(ui, window, WindowEvent::Input(Event::Files { over, paths, x, y }));
            ui.mark();
        });
    }

    // Offers the copy effect while files are held over the window, else no effect.
    fn offer(&self, effect: *mut DROPEFFECT) {
        let offered = if self.paths.borrow().is_empty() { DROPEFFECT_NONE } else { DROPEFFECT_COPY };
        if let Some(effect) = unsafe { effect.as_mut() } {
            *effect = offered;
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    // Reads the paths coming in and tells the views files are held over the window.
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let paths = data.as_ref().map(paths).unwrap_or_default();
        *self.paths.borrow_mut() = paths.clone();
        self.last.set(Some((point.x, point.y)));
        self.offer(effect);
        if !paths.is_empty() {
            self.tell(true, paths, Some(point));
        }
        Ok(())
    }

    // Tells the views where the held files are, only when the point has moved.
    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.offer(effect);
        let paths = self.paths.borrow().clone();
        if !paths.is_empty() && self.last.replace(Some((point.x, point.y))) != Some((point.x, point.y)) {
            self.tell(true, paths, Some(point));
        }
        Ok(())
    }

    // Tells the views the held files were taken away.
    fn DragLeave(&self) -> Result<()> {
        if !std::mem::take(&mut *self.paths.borrow_mut()).is_empty() {
            self.tell(false, Vec::new(), None);
        }
        Ok(())
    }

    // Tells the views the files were dropped, with their paths and the drop point.
    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let paths = data.as_ref().map(paths).unwrap_or_default();
        *self.paths.borrow_mut() = paths.clone();
        self.offer(effect);
        self.paths.borrow_mut().clear();
        self.tell(false, paths, Some(point));
        Ok(())
    }
}

// Reads the file paths a drag carries, or none when it carries no files.
fn paths(data: &IDataObject) -> Vec<PathBuf> {
    let asked = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let Ok(mut medium) = (unsafe { data.GetData(&asked) }) else {
        return Vec::new();
    };
    let found = drop_paths(HDROP(unsafe { medium.u.hGlobal }.0));
    unsafe { ReleaseStgMedium(&mut medium) };
    found
}

// Reads every file path a drop handle carries.
fn drop_paths(drop: HDROP) -> Vec<PathBuf> {
    let count = unsafe { DragQueryFileW(drop, EVERY_FILE, None) };
    let mut found = Vec::with_capacity(count as usize);
    for index in 0..count {
        let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
        let mut name = vec![0u16; length + 1];
        let copied = unsafe { DragQueryFileW(drop, index, Some(&mut name)) } as usize;
        name.truncate(copied.min(length));
        if !name.is_empty() {
            found.push(PathBuf::from(String::from_utf16_lossy(&name)));
        }
    }
    found
}

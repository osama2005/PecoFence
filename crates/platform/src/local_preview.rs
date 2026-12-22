//! An owned, temporary native preview window. Local pixels only, with a single bounded worker.

use crate::bindings::*;
use crate::preview_pixels::{self, Format, Picture};
use crate::window::{self, ClassOptions, Window, WindowBuilder, WindowClass, style};
use crate::{desktop, monitors, msg};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};
use windows_core::PCWSTR;

const POLL: usize = 0x5046;
const UNFOCUSED: u32 = msg::WM_APP + 41;
const WAIT: Duration = Duration::from_secs(10);
const KEY_SPACE: usize = 0x20;
const KEY_ESCAPE: usize = 0x1b;
const SRCCOPY: u32 = 0x00cc_0020;
const SURFACE: u32 = 0x0020_2328;
const FONT: u32 = 0x00f0_eeee;

windows_core::link!("gdi32.dll" "system" fn StretchDIBits(
    hdc: HDC, x_dst: i32, y_dst: i32, dst_w: i32, dst_h: i32, x_src: i32, y_src: i32,
    src_w: i32, src_h: i32, bits: *const core::ffi::c_void,
    info: *const BITMAPINFO, usage: u32, operation: u32
) -> i32);

struct Active {
    window: Option<Window>,
    owner: HWND,
    path: PathBuf,
    alive: Rc<Cell<bool>>,
}

impl Active {
    fn hwnd(&self) -> HWND {
        self.window.as_ref().map(Window::hwnd).unwrap_or_default()
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        if !self.alive.get() {
            // An owner may destroy its popup first. The received WM_NCDESTROY is authoritative;
            // never destroy whatever later receives the same HWND value.
            if let Some(window) = self.window.take() {
                std::mem::forget(window);
            }
        }
    }
}

struct State {
    pending: Option<Receiver<Option<Picture>>>,
    picture: Option<Picture>,
    started: Instant,
    label: String,
}

thread_local! {
    static CLASS: OnceCell<WindowClass> = const { OnceCell::new() };
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

static WORKING: AtomicBool = AtomicBool::new(false);

/// Handles supported local image/PDF extensions without calling any external preview tool.
/// The caller may use its legacy preview integrations for other, unsupported extensions.
pub fn toggle(owner: HWND, path: &Path) -> bool {
    let Some(format) = Format::for_path(path) else { return false };
    if let Some(previous) = ACTIVE.with(|a| a.borrow_mut().take()) {
        let same = previous.alive.get() && previous.owner == owner && previous.path == path;
        let in_front = same && desktop::foreground_window() == previous.hwnd();
        drop(previous);
        if same {
            if in_front && desktop::is_window(owner) && window::claim_foreground(owner) {
                window::set_focus(owner);
            }
            return true;
        }
    }
    if !desktop::is_window(owner) {
        return true;
    }

    let label: String = path.file_name().and_then(|name| name.to_str()).unwrap_or("PecoFence")
        .chars()
        .filter(|&ch| !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(160)
        .collect();
    let state = Rc::new(RefCell::new(State {
        pending: None,
        picture: None,
        started: Instant::now(),
        label: label.clone(),
    }));
    let alive = Rc::new(Cell::new(true));
    let state_in_window = state.clone();
    let alive_in_window = alive.clone();
    let bounds = popup_bounds(owner);
    let result = CLASS.with(|class| {
        if class.get().is_none() {
            let registered = WindowClass::register("PecoFence.LocalPreview", ClassOptions::default())?;
            let _ = class.set(registered);
        }
        WindowBuilder::new(class.get().expect("registered preview class"))
            .parent(owner)
            .title(&label)
            .style(style::POPUP | style::CAPTION | style::SYSMENU | style::THICKFRAME)
            .ex_style(style::EX_TOOLWINDOW)
            .bounds(bounds.0, bounds.1, bounds.2, bounds.3)
            .create(Box::new(move |hwnd, event, wp, lp| {
                match event {
                    msg::WM_TIMER if wp == POLL => {
                        poll(hwnd, &state_in_window);
                        Some(0)
                    }
                    msg::WM_PAINT => {
                        paint(hwnd, &state_in_window.borrow());
                        Some(0)
                    }
                    msg::WM_ERASEBKGND => Some(1),
                    msg::WM_SIZE => {
                        refresh(hwnd);
                        None
                    }
                    msg::WM_KEYDOWN if matches!(wp, KEY_SPACE | KEY_ESCAPE) => {
                        if lp & (1 << 30) == 0 {
                            close(hwnd, true);
                        }
                        Some(0)
                    }
                    msg::WM_ACTIVATE if wp & 0xffff == 0 => {
                        window::post_message(hwnd, UNFOCUSED, 0, 0);
                        None
                    }
                    UNFOCUSED => {
                        if desktop::foreground_window() != hwnd {
                            close(hwnd, false);
                        }
                        Some(0)
                    }
                    msg::WM_CLOSE => {
                        close(hwnd, true);
                        Some(0)
                    }
                    msg::WM_NCDESTROY => {
                        alive_in_window.set(false);
                        None
                    }
                    _ => None,
                }
            }))
    });
    let Ok(popup) = result else {
        tracing::debug!("local preview window unavailable");
        return true;
    };

    state.borrow_mut().pending = start_worker(path.to_path_buf(), format);
    let hwnd = popup.hwnd();
    popup.show_no_activate();
    ACTIVE.with(|a| {
        *a.borrow_mut() = Some(Active {
            window: Some(popup),
            owner,
            path: path.to_path_buf(),
            alive,
        });
    });
    window::set_timer(hwnd, POLL, 35);
    let _ = window::claim_foreground(hwnd);
    refresh(hwnd);
    true
}

/// Close the visible preview without restoring focus, e.g. when entering Presentation mode.
/// Outstanding background work cannot open another window; its unread result is discarded.
pub fn dismiss() {
    if let Ok(previous) = ACTIVE.try_with(|a| a.borrow_mut().take()) {
        drop(previous);
    }
}

fn popup_bounds(owner: HWND) -> (i32, i32, i32, i32) {
    let area = monitors::query(monitors::monitor_from_window(owner)).map_or(
        RECT { left: 0, top: 0, right: 900, bottom: 700 },
        |info| info.work_area,
    );
    let dpi = monitors::dpi_for_window(owner).max(96) as f32 / 96.0;
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    let w = ((720.0 * dpi) as i32).min((aw - 32).max(1));
    let h = ((580.0 * dpi) as i32).min((ah - 32).max(1));
    (area.left + (aw - w) / 2, area.top + (ah - h) / 2, w, h)
}

fn start_worker(path: PathBuf, format: Format) -> Option<Receiver<Option<Picture>>> {
    if WORKING.swap(true, Ordering::AcqRel) {
        return None; // one load only, no queued or orphaned pile of preview tasks
    }
    let (tx, rx) = channel();
    let result = std::thread::Builder::new().name("pecofence-local-preview".into()).spawn(move || {
        struct ClearOnDrop;
        impl Drop for ClearOnDrop {
            fn drop(&mut self) { WORKING.store(false, Ordering::Release); }
        }
        let _clear = ClearOnDrop;
        let mut result = preview_pixels::read(&path, format).map_err(|e| {
            tracing::debug!(error_code = ?e.code(), format = ?format, "local preview unavailable");
        }).ok();
        if let Some(picture) = &mut result {
            // GDI's RGB blit ignores alpha. Blend premultiplied pixels on the same
            // solid panel background before handing the bitmap to the UI.
            let background = [(SURFACE >> 16) as u8, (SURFACE >> 8) as u8, SURFACE as u8];
            for px in picture.image.bgra.chunks_exact_mut(4) {
                let inverse = 255 - px[3] as u16;
                for i in 0..3 {
                    px[i] = px[i].saturating_add(((background[i] as u16 * inverse + 127) / 255) as u8);
                }
                px[3] = 255;
            }
        }
        let _ = tx.send(result);
    });
    if result.is_err() {
        WORKING.store(false, Ordering::Release);
        return None;
    }
    Some(rx)
}

fn close(hwnd: HWND, restore: bool) {
    let previous = ACTIVE.try_with(|a| {
        let mut active = a.borrow_mut();
        if active.as_ref().is_some_and(|a| a.hwnd() == hwnd) {
            active.take()
        } else {
            None
        }
    }).ok().flatten();
    let Some(previous) = previous else { return };
    let owner = previous.owner;
    let in_front = restore && desktop::foreground_window() == hwnd;
    window::kill_timer(hwnd, POLL);
    drop(previous);
    if in_front && desktop::is_window(owner) && window::claim_foreground(owner) {
        window::set_focus(owner);
    }
}

fn poll(hwnd: HWND, view: &RefCell<State>) {
    let mut state = view.borrow_mut();
    let result = match state.pending.as_ref().map(Receiver::try_recv) {
        Some(Ok(result)) => result,
        Some(Err(TryRecvError::Empty)) if state.started.elapsed() < WAIT => return,
        _ => None,
    };
    let title = result.as_ref().and_then(|p| p.pdf_pages).map(|pages| {
        format!("{} · 1/{pages}", state.label)
    });
    state.picture = result;
    state.pending = None;
    drop(state);
    window::kill_timer(hwnd, POLL);
    if let Some(title) = title {
        window::set_title(hwnd, &title);
    }
    refresh(hwnd);
}

fn refresh(hwnd: HWND) {
    // SAFETY: invalidates this HWND; no foreign buffer is transferred.
    unsafe { InvalidateRect(Some(hwnd), None, false); }
}

fn paint(hwnd: HWND, state: &State) {
    // SAFETY: all GDI calls are on the owning UI thread. Bitmap metadata and bytes are
    // from the bounded decoder, and the buffers outlive the synchronous blit.
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        let mut rect = RECT::default();
        if !dc.0.is_null() && GetClientRect(hwnd, &mut rect).as_bool() {
            let brush = CreateSolidBrush(COLORREF(SURFACE));
            let _ = FillRect(dc, &rect, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            if let Some(picture) = &state.picture {
                let image = &picture.image;
                let (w, h) = (image.width, image.height);
                if w != 0 && h != 0 && image.bgra.len() == w as usize * h as usize * 4 {
                    let (aw, ah) = ((rect.right - rect.left - 24).max(1), (rect.bottom - rect.top - 24).max(1));
                    let scale = (aw as f64 / w as f64).min(ah as f64 / h as f64).min(1.0);
                    let (dw, dh) = ((w as f64 * scale).round().max(1.0) as i32, (h as f64 * scale).round().max(1.0) as i32);
                    let (x, y) = ((rect.right - rect.left - dw) / 2, (rect.bottom - rect.top - dh) / 2);
                    let mut info = BITMAPINFO::default();
                    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                    info.bmiHeader.biWidth = w as i32;
                    info.bmiHeader.biHeight = -(h as i32);
                    info.bmiHeader.biPlanes = 1;
                    info.bmiHeader.biBitCount = 32;
                    info.bmiHeader.biCompression = BI_RGB as u32;
                    let _ = StretchDIBits(dc, x, y, dw, dh, 0, 0, w as i32, h as i32,
                        image.bgra.as_ptr().cast(), &info, DIB_RGB_COLORS as u32, SRCCOPY);
                }
            } else {
                let text = if state.pending.is_some() {
                    pecofence_core::i18n::text("正在读取…")
                } else {
                    pecofence_core::i18n::text("这一项没有执行，请再试一次。")
                };
                let wide = crate::wide::to_wide(text);
                let _ = SetTextColor(dc, COLORREF(FONT));
                let _ = SetBkMode(dc, 1); // TRANSPARENT
                let _ = DrawTextW(dc, PCWSTR(wide.as_ptr()), -1, &mut rect, 0x25); // CENTER|VCENTER|SINGLELINE
            }
        }
        let _ = EndPaint(hwnd, &paint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_native_popup_closes_via_the_same_space_message_as_the_keyboard() {
        let class = WindowClass::register("PecoFence.LocalPreview.TestOwner", ClassOptions::default()).unwrap();
        let owner = WindowBuilder::new(&class)
            .title("Preview test owner")
            .bounds(10, 10, 90, 80)
            .create(Box::new(|_, _, _, _| None))
            .unwrap();
        let path = std::env::temp_dir().join(format!("pecofence-preview-test-{}.bmp", std::process::id()));
        std::fs::write(&path, [0x42, 0x4d, 58, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0,
            40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 24, 0,
            0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 0]).unwrap();

        // Probe the same bounded local-file reader independently from foreground availability.
        let picture = preview_pixels::read(&path, Format::Bmp).expect("selected file decoded from local disk");
        assert_eq!(picture.image.bgra, [0, 0, 255, 255]);
        assert!(toggle(owner.hwnd(), &path));
        let popup = ACTIVE.with(|a| a.borrow().as_ref().unwrap().hwnd());
        assert!(desktop::is_window(popup));
        // A held Space cannot close; the next independent press can.
        window::send_message(popup, msg::WM_KEYDOWN, KEY_SPACE, 1 << 30);
        assert!(desktop::is_window(popup));
        window::send_message(popup, msg::WM_KEYDOWN, KEY_SPACE, 0);
        assert!(!desktop::is_window(popup));
        assert!(ACTIVE.with(|a| a.borrow().is_none()));
        window::pump_while(|| WORKING.load(Ordering::Acquire), Duration::from_secs(4));
        assert!(!WORKING.load(Ordering::Acquire));
        owner.show_no_activate();
        assert!(toggle(owner.hwnd(), &path));
        let popup = ACTIVE.with(|a| a.borrow().as_ref().unwrap().hwnd());
        let claimed = desktop::foreground_window() == popup;
        println!("preview test owns foreground: {claimed}");
        window::send_message(popup, msg::WM_KEYDOWN, KEY_ESCAPE, 0);
        assert!(!desktop::is_window(popup));
        assert!(ACTIVE.with(|a| a.borrow().is_none()));
        if claimed {
            assert_eq!(desktop::foreground_window(), owner.hwnd());
        }
        window::pump_while(|| WORKING.load(Ordering::Acquire), Duration::from_secs(4));
        assert!(!WORKING.load(Ordering::Acquire));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 58);
        std::fs::remove_file(path).unwrap();
    }
}

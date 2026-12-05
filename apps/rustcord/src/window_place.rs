//! The window opens where it was last closed: on the same monitor, at the
//! same position and size, maximized or not (`window.json` in RustCord's
//! config folder). Windows only for now; elsewhere it opens at its default
//! size.

use std::path::{Path, PathBuf};

/// The window's restored (not maximized) bounds in screen pixels, and
/// whether it was maximized.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

/// Where it is kept. Test windows (`RUSTCORD_KEEP_OTHERS`) and the demo keep
/// none, so they never move yours, unless given their own
/// `RUSTCORD_DEV_WINDOW` file.
pub fn file(demo: bool) -> Option<PathBuf> {
    if let Some(f) = crate::diagnostics::dev_var_os("RUSTCORD_DEV_WINDOW") {
        return Some(f.into());
    }
    if demo || std::env::var_os("RUSTCORD_KEEP_OTHERS").is_some() {
        return None;
    }
    crate::accounts::config_dir().map(|d| d.join("window.json"))
}

pub fn load(file: Option<&Path>) -> Option<Placement> {
    file.and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| serde_json::from_str(&s).ok())
}

pub fn save(file: Option<&Path>, place: &Placement) {
    if let Some(f) = file {
        crate::features::write_json(f, place);
    }
}

/// Where a window kept at `place` goes on a monitor whose work area is
/// `work` (left, top, right, bottom): wholly on it, no larger than it, and
/// in its middle when `place`'s own monitor is gone. (x, y, width, height).
#[cfg(any(windows, test))]
fn fit(place: &Placement, work: [i32; 4], unplugged: bool) -> [i32; 4] {
    let [left, top, right, bottom] = work;
    let width = place.width.min(right - left);
    let height = place.height.min(bottom - top);
    if unplugged {
        [left + (right - left - width) / 2, top + (bottom - top - height) / 2, width, height]
    } else {
        [place.x.clamp(left, right - width), place.y.clamp(top, bottom - height), width, height]
    }
}

/// Where a new window should open, in egui points as eframe's
/// `ViewportBuilder` takes them: (position, inner size, maximized).
#[cfg(windows)]
pub use win::{apply, drop_caption, initial, read};

#[cfg(not(windows))]
pub fn drop_caption(_: isize) {}

#[cfg(not(windows))]
pub fn initial(_: &Placement) -> Option<([f32; 2], [f32; 2], bool)> {
    None
}

#[cfg(not(windows))]
pub fn read(_: isize) -> Option<Placement> {
    None
}
#[cfg(not(windows))]
#[allow(dead_code)]
pub fn apply(_: isize, _: &Placement) {}

#[cfg(windows)]
mod win {
    use super::Placement;
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    unsafe fn work_area(monitor: HMONITOR) -> Option<RECT> {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
    }

    /// Where the window is now (or would be, restored), as RustCord keeps it.
    pub fn read(hwnd: isize) -> Option<Placement> {
        if hwnd == 0 {
            return None;
        }
        unsafe {
            let h = hwnd as HWND;
            let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
            wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(h, &mut wp) == 0 {
                return None;
            }
            // A window on the taskbar gets its bounds in "workspace"
            // coordinates, which start at the main monitor's work area
            // (they differ from the screen's with the taskbar at the top or
            // left); a tool window gets screen coordinates.
            let (dx, dy) = if GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 {
                (0, 0)
            } else {
                let work = work_area(MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY))?;
                (work.left, work.top)
            };
            let r = wp.rcNormalPosition;
            let shown = wp.showCmd as i32;
            let maximized = shown == SW_SHOWMAXIMIZED || (shown == SW_SHOWMINIMIZED && wp.flags & WPF_RESTORETOMAXIMIZED != 0);
            Some(Placement { x: r.left + dx, y: r.top + dy, width: r.right - r.left, height: r.bottom - r.top, maximized })
        }
    }

    /// Take the title-bar style (`WS_CAPTION`) off the window, and keep it off.
    ///
    /// winit makes a window without decorations as a normal captioned
    /// window whose client area it stretches over the title bar (in
    /// WM_NCCALCSIZE). Intel's older OpenGL drivers (HD 4000 to 6000 and
    /// the like) ignore that stretch and place the picture where the
    /// client area of a captioned window would be: a black bar the title
    /// bar's height along the top, the bottom cut off, and every click
    /// landing that far above what the cursor points at. Without the
    /// caption style the client area and the picture agree. winit puts the
    /// style back whenever it changes the window's state (maximize, show),
    /// so a subclass strips it from every style change too.
    pub fn drop_caption(hwnd: isize) {
        use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
        unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
            if msg == WM_STYLECHANGING && w as i32 == GWL_STYLE {
                let s = &mut *(l as *mut STYLESTRUCT);
                s.styleNew &= !WS_CAPTION;
            }
            if msg == WM_GETMINMAXINFO {
                // Without a caption Windows maximizes the window over the
                // whole monitor, taskbar included (winit then draws only
                // the work area: a black strip over the taskbar). Maximized
                // to the monitor's work area instead.
                let r = DefSubclassProc(h, msg, w, l);
                let mut info: MONITORINFO = std::mem::zeroed();
                info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
                if GetMonitorInfoW(monitor, &mut info) != 0 {
                    let (m, work) = (info.rcMonitor, info.rcWork);
                    let mmi = &mut *(l as *mut MINMAXINFO);
                    mmi.ptMaxPosition = POINT { x: work.left - m.left, y: work.top - m.top };
                    mmi.ptMaxSize = POINT { x: work.right - work.left, y: work.bottom - work.top };
                }
                return r;
            }
            DefSubclassProc(h, msg, w, l)
        }
        if hwnd == 0 {
            return;
        }
        unsafe {
            let h = hwnd as HWND;
            SetWindowSubclass(h, Some(proc), 0x5243_4150, 0);
            let style = GetWindowLongW(h, GWL_STYLE) as u32 & !WS_CAPTION;
            SetWindowLongW(h, GWL_STYLE, style as i32);
            SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// The saved placement as `ViewportBuilder` bounds, so the window is
    /// created where it belongs instead of being moved there after its
    /// OpenGL surface exists. Some drivers (Intel's integrated GPUs above
    /// all) keep the surface at the size the window had when it was made:
    /// a window resized afterwards then shows a black bar along its top,
    /// the picture is drawn lower than it is, and every click lands above
    /// what the cursor points at.
    ///
    /// egui-winit turns points into pixels with the main monitor's scale
    /// (eframe has no zoom yet when it makes the window), so the pixels are
    /// divided by that. The process is made per-monitor DPI aware first, as
    /// winit would make it, so the monitors' bounds read in real pixels.
    pub fn initial(place: &Placement) -> Option<([f32; 2], [f32; 2], bool)> {
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI};
        if place.width <= 0 || place.height <= 0 {
            return None;
        }
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let rect = RECT { left: place.x, top: place.y, right: place.x + place.width, bottom: place.y + place.height };
            let mut monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
            let unplugged = monitor.is_null();
            if unplugged {
                monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTOPRIMARY);
            }
            let work = work_area(monitor)?;
            let [x, y, width, height] = super::fit(place, [work.left, work.top, work.right, work.bottom], unplugged);
            let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let (mut dx, mut dy) = (96u32, 96u32);
            let scale = if GetDpiForMonitor(primary, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) == 0 { dx as f32 / 96.0 } else { 1.0 };
            let scale = if scale > 0.0 { scale } else { 1.0 };
            Some(([x as f32 / scale, y as f32 / scale], [width as f32 / scale, height as f32 / scale], place.maximized))
        }
    }

    /// Put the window, still hidden before its first frame, where `place`
    /// says. It always comes back whole on a monitor: on the main one, in
    /// the middle, if its own was unplugged, and never larger than the
    /// monitor's work area.
    #[allow(dead_code)]
    pub fn apply(hwnd: isize, place: &Placement) {
        if hwnd == 0 || place.width <= 0 || place.height <= 0 {
            return;
        }
        unsafe {
            let h = hwnd as HWND;
            let rect = RECT { left: place.x, top: place.y, right: place.x + place.width, bottom: place.y + place.height };
            let mut monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
            let unplugged = monitor.is_null();
            if unplugged {
                monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTOPRIMARY);
            }
            let Some(work) = work_area(monitor) else { return };
            let [x, y, width, height] = super::fit(place, [work.left, work.top, work.right, work.bottom], unplugged);
            // Twice: a first move onto a monitor with another scale makes
            // the window resize itself for that scale.
            for _ in 0..2 {
                SetWindowPos(h, std::ptr::null_mut(), x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            if place.maximized {
                // Maximized while hidden, as winit does it, but cloaked so
                // that the moment it is shown for that never reaches the
                // screen. It keeps the bounds above for when it's restored.
                let cloak = |on: i32| DwmSetWindowAttribute(h, DWMWA_CLOAK as u32, &on as *const i32 as *const core::ffi::c_void, 4);
                cloak(1);
                ShowWindow(h, SW_MAXIMIZE);
                ShowWindow(h, SW_HIDE);
                cloak(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{fit, Placement};

    const SECOND: [i32; 4] = [2560, 0, 4480, 1000];

    #[test]
    fn stays_where_it_was() {
        let place = Placement { x: 3000, y: 60, width: 1300, height: 800, maximized: false };
        assert_eq!(fit(&place, SECOND, false), [3000, 60, 1300, 800]);
    }

    #[test]
    fn comes_back_wholly_on_its_monitor() {
        let off_the_edge = Placement { x: 4000, y: -40, width: 1300, height: 800, maximized: false };
        assert_eq!(fit(&off_the_edge, SECOND, false), [3180, 0, 1300, 800]);
        let too_big = Placement { x: 2500, y: 0, width: 2500, height: 1400, maximized: true };
        assert_eq!(fit(&too_big, SECOND, false), [2560, 0, 1920, 1000]);
    }

    #[test]
    fn unplugged_monitor_means_the_middle_of_the_main_one() {
        let place = Placement { x: 6000, y: 60, width: 1300, height: 800, maximized: false };
        assert_eq!(fit(&place, [0, 0, 2560, 1000], true), [630, 100, 1300, 800]);
    }
}

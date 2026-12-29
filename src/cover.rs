//! Pause rule: is the wallpaper on a monitor completely hidden by a window?
//!
//! The wallpaper is below every other window, so one opaque window that covers
//! the monitor hides it, wherever that window is in the z-order. Checking only
//! the focused window would miss a game on the other monitor.

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

use crate::desktop::{Monitor, class_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    fn contains(&self, o: &Rect) -> bool {
        self.left <= o.left && self.top <= o.top && self.right >= o.right && self.bottom >= o.bottom
    }
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// What the rule needs to know about a top-level window.
#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub rect: Rect,
    /// Visible, not minimized and not cloaked (cloaked = other virtual desktop, suspended app).
    pub shown: bool,
    pub maximized_here: bool,
    /// Click-through or translucent, for example a snow or performance overlay.
    pub see_through: bool,
    /// Desktop, taskbar and similar parts of the shell.
    pub shell: bool,
}

pub fn hides_wallpaper(w: &WindowInfo, monitor: &Rect) -> bool {
    w.shown && !w.see_through && !w.shell && (w.maximized_here || w.rect.contains(monitor))
}

fn is_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

/// Asks Windows whether any window currently hides the wallpaper on this monitor.
pub fn monitor_is_covered(monitor: &Monitor) -> bool {
    struct Search<'a> {
        monitor: &'a Monitor,
        found: bool,
    }

    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        // SAFETY: param is the Search below, alive for the whole EnumWindows call.
        let search = unsafe { &mut *(param.0 as *mut Search) };
        if let Some(info) = inspect(hwnd, search.monitor) {
            search.found = hides_wallpaper(&info, &search.monitor.rect);
        }
        BOOL::from(!search.found)
    }

    let mut search = Search {
        monitor,
        found: false,
    };
    // Returns an error when the callback stops early, which is the normal "found" case.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found
}

/// Cheap checks first: most windows are hidden and drop out at once.
fn inspect(hwnd: HWND, monitor: &Monitor) -> Option<WindowInfo> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let maximized_here = IsZoomed(hwnd).as_bool()
            && MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == monitor.handle;
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        if !maximized_here && !Rect::from(rect).contains(&monitor.rect) {
            return None;
        }

        // The visible frame, without the invisible resize border.
        let mut frame = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            size_of::<RECT>() as u32,
        )
        .is_ok()
        {
            rect = frame;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);

        Some(WindowInfo {
            rect: rect.into(),
            shown: cloaked == 0,
            maximized_here,
            see_through: is_see_through(hwnd),
            shell: is_shell_class(&class_name(hwnd)),
        })
    }
}

unsafe fn is_see_through(hwnd: HWND) -> bool {
    let ex = WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32);
    if ex.contains(WS_EX_TRANSPARENT) {
        return true;
    }
    if !ex.contains(WS_EX_LAYERED) {
        return false;
    }
    let mut alpha = 0u8;
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS::default();
    match unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) } {
        Ok(()) => flags.contains(LWA_COLORKEY) || (flags.contains(LWA_ALPHA) && alpha < 255),
        // Per-pixel alpha: the content cannot be known, so keep rendering.
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: Rect = Rect {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1440,
    };
    const LEFT: Rect = Rect {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };

    fn window(rect: Rect) -> WindowInfo {
        WindowInfo {
            rect,
            shown: true,
            maximized_here: false,
            see_through: false,
            shell: false,
        }
    }

    #[test]
    fn fullscreen_window_hides_only_its_monitor() {
        assert!(hides_wallpaper(&window(PRIMARY), &PRIMARY));
        assert!(!hides_wallpaper(&window(PRIMARY), &LEFT));
        assert!(hides_wallpaper(&window(LEFT), &LEFT));
    }

    #[test]
    fn window_across_all_monitors_hides_both() {
        let all = Rect {
            left: -1920,
            ..PRIMARY
        };
        assert!(hides_wallpaper(&window(all), &PRIMARY));
        assert!(hides_wallpaper(&window(all), &LEFT));
    }

    #[test]
    fn maximized_window_counts_although_the_taskbar_stays_free() {
        let mut w = window(Rect {
            bottom: 1392,
            ..PRIMARY
        });
        assert!(!hides_wallpaper(&w, &PRIMARY));
        w.maximized_here = true;
        assert!(hides_wallpaper(&w, &PRIMARY));
    }

    #[test]
    fn overlays_shell_and_hidden_windows_do_not_count() {
        let base = window(PRIMARY);
        for w in [
            WindowInfo {
                see_through: true,
                ..base.clone()
            },
            WindowInfo {
                shell: true,
                ..base.clone()
            },
            WindowInfo {
                shown: false,
                maximized_here: true,
                ..base
            },
        ] {
            assert!(!hides_wallpaper(&w, &PRIMARY), "{w:?}");
        }
    }
}

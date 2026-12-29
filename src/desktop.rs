//! Finds the desktop's window hierarchy and places our window behind the icons.
//!
//! Windows has no official API for this. Message 0x052C asks Progman to put the
//! wallpaper on its own window. Where the icons end up depends on the version:
//!
//! * Classic: the icon view (SHELLDLL_DefView) moves into a top-level WorkerW.
//!   The next WorkerW behind it shows the wallpaper and becomes our parent.
//! * Raised (Windows 11 24H2 and later): the icon view stays a layered child of
//!   Progman and the wallpaper WorkerW is a child below it. We go in between.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, Result, w};

use crate::cover::Rect;

#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub handle: HMONITOR,
    pub rect: Rect,
}

pub fn primary_monitor() -> Result<Monitor> {
    unsafe {
        let handle = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(handle, &mut info).ok()?;
        Ok(Monitor {
            handle,
            rect: info.rcMonitor.into(),
        })
    }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

#[derive(Clone, Copy, Debug)]
pub enum Layout {
    Classic { worker: HWND },
    Raised { progman: HWND, icons: HWND },
}

impl Layout {
    pub fn parent(&self) -> HWND {
        match *self {
            Layout::Classic { worker } => worker,
            Layout::Raised { progman, .. } => progman,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Layout::Classic { .. } => "classic (WorkerW)",
            Layout::Raised { .. } => "raised (Progman, 24H2 and later)",
        }
    }
}

pub fn detect() -> Result<Layout> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None)?;
        // 0xD / 0x1 is what current Windows versions expect; older ones ignore the values.
        // Bounded wait: a busy Explorer must not hang us.
        SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            None,
        );

        if let Ok(icons) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None) {
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32);
            if ex.contains(WS_EX_NOREDIRECTIONBITMAP) {
                return Ok(Layout::Raised { progman, icons });
            }
        }

        // Classic: find the top-level window with the icons, then the WorkerW behind it.
        let mut host = None;
        while let Ok(next) = FindWindowExW(None, host, w!("WorkerW"), None) {
            if FindWindowExW(Some(next), None, w!("SHELLDLL_DefView"), None).is_ok() {
                let worker = FindWindowExW(None, Some(next), w!("WorkerW"), None)?;
                return Ok(Layout::Classic { worker });
            }
            host = Some(next);
        }
        Err(Error::new(
            windows::Win32::Foundation::E_FAIL,
            "the desktop has an unknown window layout",
        ))
    }
}

/// Moves our child window over the monitor, directly below the icons.
pub fn place(hwnd: HWND, layout: &Layout, monitor: &Rect) -> Result<()> {
    let mut origin = [POINT {
        x: monitor.left,
        y: monitor.top,
    }];
    let after = match *layout {
        Layout::Classic { .. } => HWND_TOP,
        Layout::Raised { icons, .. } => icons,
    };
    unsafe {
        MapWindowPoints(None, Some(layout.parent()), &mut origin);
        SetWindowPos(
            hwnd,
            Some(after),
            origin[0].x,
            origin[0].y,
            monitor.width(),
            monitor.height(),
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    }
}

/// Lets Explorer repaint the normal wallpaper after our window is gone.
/// The user's wallpaper setting is never touched.
pub fn repaint(layout: &Layout) {
    unsafe {
        let _ = RedrawWindow(
            Some(layout.parent()),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
        );
    }
}

//! Milestone 1: one built-in shader behind the desktop icons of the primary monitor.
//!
//! The main thread owns the window and decides when to pause. A second thread
//! owns the GPU. Our window is a child of Explorer's, which ties the input
//! queues of both threads together, so the main thread must never block.

mod cover;
mod desktop;
mod gpu;
mod pacing;
mod shader;
mod stats;

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Owned, w};

use cover::Rect;

const COLORS: [u32; 3] = [0x071326, 0x14506B, 0x6FC3B2];

const MSG_GPU_READY: u32 = WM_APP;
const MSG_CHECK_COVER: u32 = WM_APP + 1;
const MSG_STOP: u32 = WM_APP + 2;
const MSG_GPU_RELEASED: u32 = WM_APP + 3;
const TIMER_SAFETY: usize = 1;
const TIMER_SETTLE: usize = 2;
const TIMER_END: usize = 3;

/// A pause this long is probably a game or a film. Then the GPU is released
/// completely, which gives back nearly all memory. Shorter pauses keep it,
/// because starting it again takes a moment.
const RELEASE_AFTER: Duration = Duration::from_secs(30);

/// Target for callbacks that Windows gives no user pointer.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

struct Options {
    fps: u32,
    scale: f32,
    speed: f64,
    seconds: Option<u32>,
    /// Keep rendering while covered. Only for measuring.
    no_pause: bool,
    /// Measure GPU time per frame. Off by default, because it costs a little itself.
    gpu_time: bool,
}

fn options() -> Result<Options, String> {
    let mut o = Options {
        fps: 30,
        scale: 0.5,
        speed: 1.0,
        seconds: None,
        no_pause: false,
        gpu_time: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(name) = args.next() {
        match name.as_str() {
            "--no-pause" => {
                o.no_pause = true;
                continue;
            }
            "--gpu-time" => {
                o.gpu_time = true;
                continue;
            }
            _ => {}
        }
        let value = args.next().ok_or(format!("{name} needs a value"))?;
        let bad = || format!("{value} is not a valid value for {name}");
        match name.as_str() {
            "--fps" => o.fps = value.parse().map_err(|_| bad())?,
            "--scale" => o.scale = value.parse().map_err(|_| bad())?,
            "--seconds" => o.seconds = Some(value.parse().map_err(|_| bad())?),
            _ => return Err(format!("unknown option {name}")),
        }
    }
    if !(10..=60).contains(&o.fps) {
        return Err("--fps must be 10 to 60".into());
    }
    if !(0.25..=1.0).contains(&o.scale) {
        return Err("--scale must be 0.25 to 1.0".into());
    }
    if o.seconds.is_some_and(|s| s == 0 || s > 86_400) {
        return Err("--seconds must be 1 to 86400".into());
    }
    Ok(o)
}

/// State shared by both threads.
struct Shared {
    paused: AtomicBool,
    quit: AtomicBool,
    /// Auto-reset event: `paused` or `quit` changed.
    changed: Owned<HANDLE>,
    frames: AtomicU64,
    gpu_ms: Mutex<Vec<f32>>,
    error: Mutex<Option<String>>,
}

// SAFETY: the event handle may be used from any thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn set(&self, flag: &AtomicBool, value: bool) {
        flag.store(value, Ordering::Release);
        let _ = unsafe { SetEvent(*self.changed) };
    }
}

fn main() -> ExitCode {
    match options().and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("driftwall: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(options: Options) -> Result<(), String> {
    let step = |what: &'static str| move |e: windows::core::Error| format!("{what}: {e}");
    let monitor = desktop::primary_monitor().map_err(step("cannot read the primary monitor"))?;
    let layout = desktop::detect().map_err(step("cannot find the desktop window"))?;
    let hwnd = create_window(&layout).map_err(step("cannot create the wallpaper window"))?;
    WINDOW.store(hwnd.0 as isize, Ordering::Release);
    println!(
        "desktop: {}, {}x{}, {} fps, render scale {}",
        layout.name(),
        monitor.rect.width(),
        monitor.rect.height(),
        options.fps,
        options.scale
    );

    let shared = Arc::new(Shared {
        paused: AtomicBool::new(true),
        quit: AtomicBool::new(false),
        changed: unsafe {
            Owned::new(
                CreateEventW(None, false, false, None).map_err(step("cannot create an event"))?,
            )
        },
        frames: AtomicU64::new(0),
        gpu_ms: Mutex::default(),
        error: Mutex::default(),
    });

    let (seconds, no_pause) = (options.seconds, options.no_pause);
    let renderer = {
        let shared = shared.clone();
        let window = hwnd.0 as isize;
        std::thread::spawn(move || {
            if let Err(e) = render_loop(&shared, window, &options) {
                *shared.error.lock().unwrap() = Some(e);
                post(MSG_STOP);
            }
        })
    };

    let hooks = watch_windows();
    let _ = unsafe { SetConsoleCtrlHandler(Some(on_console_stop), true) };

    let mut recorder = stats::Recorder::new(true);
    let mut running = false;
    let mut msg = MSG::default();
    // GetMessage returns 0 for WM_QUIT and -1 for errors; both end the loop.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match (msg.message, msg.wParam.0) {
            (MSG_GPU_READY, _) => {
                desktop::place(hwnd, &layout, &monitor.rect)
                    .map_err(step("cannot place the wallpaper window"))?;
                if running {
                    continue;
                }
                running = true;
                recorder = stats::Recorder::new(true);
                unsafe {
                    // The tolerance lets Windows combine this wake-up with others.
                    SetCoalescableTimer(Some(hwnd), TIMER_SAFETY, 1000, None, 250);
                    if let Some(s) = seconds {
                        SetTimer(Some(hwnd), TIMER_END, s * 1000, None);
                    }
                }
                post(MSG_CHECK_COVER);
            }
            // Without a surface the window would be blank. Show the normal wallpaper.
            (MSG_GPU_RELEASED, _) => {
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            (MSG_STOP, _) | (WM_TIMER, TIMER_END) => break,
            (MSG_CHECK_COVER, _) if running => {
                // Animations finish shortly after the event, so look twice.
                unsafe { SetTimer(Some(hwnd), TIMER_SETTLE, 300, None) };
                let covered = !no_pause && cover::monitor_is_covered(&monitor);
                apply_cover(&shared, covered, &mut recorder);
            }
            (WM_TIMER, id) if running => {
                if id == TIMER_SETTLE {
                    let _ = unsafe { KillTimer(Some(hwnd), TIMER_SETTLE) };
                }
                let covered = !no_pause && cover::monitor_is_covered(&monitor);
                apply_cover(&shared, covered, &mut recorder);
            }
            _ => unsafe {
                DispatchMessageW(&msg);
            },
        }
    }

    // Last sample first: afterwards the GPU memory is already released.
    let paused = shared.paused.load(Ordering::Acquire);
    record(&shared, &mut recorder, paused);

    // The surface must be gone before its window.
    shared.set(&shared.quit, true);
    let _ = renderer.join();
    for hook in hooks {
        let _ = unsafe { UnhookWinEvent(hook) };
    }
    let _ = unsafe { DestroyWindow(hwnd) };
    desktop::repaint(&layout);

    if let Some(e) = shared.error.lock().unwrap().take() {
        return Err(e);
    }
    println!("visible: {}", recorder.visible);
    println!("paused:  {}", recorder.paused);
    Ok(())
}

fn record(shared: &Shared, recorder: &mut stats::Recorder, paused: bool) {
    let frames = shared.frames.swap(0, Ordering::Relaxed);
    let gpu_ms = std::mem::take(&mut *shared.gpu_ms.lock().unwrap());
    recorder.update(frames, gpu_ms, paused);
}

fn apply_cover(shared: &Shared, covered: bool, recorder: &mut stats::Recorder) {
    let was = shared.paused.load(Ordering::Acquire);
    record(shared, recorder, covered);
    if covered != was {
        println!("{}", if covered { "paused" } else { "running" });
        shared.set(&shared.paused, covered);
    }
}

fn create_window(layout: &desktop::Layout) -> windows::core::Result<HWND> {
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_ERASEBKGND => LRESULT(1),
            // Also arrives when Explorer goes away and takes its children along.
            WM_DESTROY => unsafe {
                PostQuitMessage(0);
                LRESULT(0)
            },
            _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        }
    }

    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let class = w!("DriftwallWallpaper");
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            // A raised desktop has no surface of its own: its children must be layered.
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
            class,
            w!("Driftwall"),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(layout.parent()),
            None,
            Some(instance),
            None,
        )?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        Ok(hwnd)
    }
}

fn post(message: u32) {
    let hwnd = HWND(WINDOW.load(Ordering::Acquire) as *mut _);
    let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) };
}

unsafe extern "system" fn on_console_stop(_: u32) -> BOOL {
    post(MSG_STOP);
    // Closing the console ends the process when this returns; leave time to clean up.
    std::thread::sleep(Duration::from_millis(500));
    BOOL::from(true)
}

/// Out-of-context notifications about other windows. Nothing is injected anywhere.
fn watch_windows() -> Vec<HWINEVENTHOOK> {
    unsafe extern "system" fn changed(
        _: HWINEVENTHOOK,
        _: u32,
        _: HWND,
        object: i32,
        _: i32,
        _: u32,
        _: u32,
    ) {
        if object == OBJID_WINDOW.0 {
            post(MSG_CHECK_COVER);
        }
    }

    [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
    ]
    .into_iter()
    .map(|(first, last)| unsafe {
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        SetWinEventHook(first, last, None, Some(changed), 0, 0, flags)
    })
    .filter(|hook| !hook.is_invalid())
    .collect()
}

fn render_loop(shared: &Shared, window: isize, options: &Options) -> Result<(), String> {
    let monitor = desktop::primary_monitor().map_err(|e| e.to_string())?;
    let rect = monitor.rect;
    let setup = gpu::Setup {
        window: HWND(window as *mut _),
        monitor: monitor.handle,
        size: [rect.width() as u32, rect.height() as u32],
        scale: options.scale,
        colors: COLORS,
        gpu_time: options.gpu_time,
    };
    let timer = unsafe {
        CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
        .map(|h| Owned::new(h))
    }
    .map_err(|e| format!("cannot create a timer: {e}"))?;

    let origin = Instant::now();
    let mut pacer = pacing::Pacer::new(options.fps, origin.elapsed());
    let mut clock = pacing::ShaderClock::default();

    // Opens the GPU and draws one frame, so that the window never shows up blank.
    let open = |clock: &mut pacing::ShaderClock| {
        let start = Instant::now();
        let mut gpu = gpu::Gpu::new(&setup)?;
        gpu.render(&gpu::Inputs {
            mouse: mouse_in(&rect),
            time: clock.tick(origin.elapsed(), options.speed),
        })?;
        println!("gpu: {}, ready in {:?}", gpu.adapter, start.elapsed());
        post(MSG_GPU_READY);
        Ok::<_, String>(gpu)
    };
    let mut gpu = Some(open(&mut clock)?);

    while !shared.quit.load(Ordering::Acquire) {
        if shared.paused.load(Ordering::Acquire) {
            clock.pause();
            // Once the GPU is released, this thread does not wake up at all.
            let limit = match gpu {
                Some(_) => RELEASE_AFTER.as_millis() as u32,
                None => INFINITE,
            };
            if unsafe { WaitForSingleObject(*shared.changed, limit) } == WAIT_TIMEOUT {
                gpu = None;
                println!("gpu released");
                post(MSG_GPU_RELEASED);
            }
            pacer.restart(origin.elapsed());
            continue;
        }
        let gpu = match &mut gpu {
            Some(gpu) => gpu,
            None => gpu.insert(open(&mut clock)?),
        };

        let wait = pacer.wait(origin.elapsed());
        if !wait.is_zero() {
            // Negative means relative, in units of 100 ns.
            let due = -(wait.as_nanos() as i64 / 100).max(1);
            unsafe {
                SetWaitableTimer(*timer, &due, 0, None, None, false)
                    .map_err(|e| format!("cannot start the timer: {e}"))?;
                WaitForMultipleObjects(&[*shared.changed, *timer], false, INFINITE);
            }
            continue;
        }

        let now = origin.elapsed();
        pacer.frame_started(now);
        let inputs = gpu::Inputs {
            mouse: mouse_in(&rect),
            time: clock.tick(now, options.speed),
        };
        if let Some(ms) = gpu.render(&inputs)? {
            shared.gpu_ms.lock().unwrap().push(ms);
        }
        shared.frames.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

fn mouse_in(rect: &Rect) -> [f32; 2] {
    let mut p = POINT::default();
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return [0.5, 0.5];
    }
    let part = |v: i32, start: i32, size: i32| ((v - start) as f32 / size as f32).clamp(0.0, 1.0);
    [
        part(p.x, rect.left, rect.width()),
        part(p.y, rect.top, rect.height()),
    ]
}

#[cfg(test)]
mod tests {
    const PROMPT: &str = include_str!("../wallpapers/AGENTS.md");
    const BUILT_IN: &str = include_str!("shaders/slow_tide.wgsl");

    fn prompt_block(language: &str) -> String {
        let text = PROMPT.replace("\r\n", "\n");
        let start = format!("```{language}\n");
        let from = text.find(&start).expect("block is missing") + start.len();
        let len = text[from..].find("```").expect("block never ends");
        text[from..from + len].to_string()
    }

    #[test]
    fn built_in_shader_is_the_example_from_the_prompt() {
        assert_eq!(prompt_block("wgsl"), BUILT_IN.replace("\r\n", "\n"));
    }

    #[test]
    fn built_in_shaders_compile() {
        use crate::shader::{ShaderStage, compile};
        compile(BUILT_IN, ShaderStage::Fragment, "fs_main").unwrap();
        let vertex = include_str!("shaders/fullscreen.wgsl");
        compile(vertex, ShaderStage::Vertex, "vs_main").unwrap();
    }
}

//! The running wallpaper.
//!
//! The main thread owns the window and decides when to pause. A second thread
//! owns the GPU. Our window is a child of Explorer's, which ties the input
//! queues of both threads together, so the main thread must never block.
//! Two more threads sleep until a command or a changed file arrives.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Owned, w};

use crate::cover::{self, Rect};
use crate::loader::{self, Scene};
use crate::wallpaper::{self, Problem, Source};
use crate::{desktop, gpu, pacing, pipe, state, stats};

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

#[derive(Default)]
pub struct Options {
    /// `None` means the last wallpaper, or the built-in one.
    pub folder: Option<PathBuf>,
    /// Running in a terminal: report what happens, and the cost at the end.
    pub report: bool,
    pub seconds: Option<u32>,
    /// Keep rendering while covered. Only for measuring.
    pub no_pause: bool,
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Mode {
    Running,
    /// The user paused. The picture stays on screen.
    Frozen,
    /// Nobody can see the wallpaper.
    Covered,
}

/// A wallpaper on its way to the render thread.
struct Next {
    scene: Scene,
    folder: Option<PathBuf>,
    /// A live reload keeps the shader time, a new wallpaper starts at zero.
    restart: bool,
    accepted: Sender<Result<(), String>>,
}

/// A `set` command on its way to the loader thread.
struct Request {
    folder: PathBuf,
    answer: Sender<Value>,
}

/// What `status` shows.
#[derive(Default)]
struct Live {
    name: String,
    folder: Option<PathBuf>,
    fps: f32,
    gpu_ms: VecDeque<f32>,
    /// Why the wallpaper is not the one the user expects.
    note: Option<String>,
}

/// State shared by all threads.
struct Shared {
    mode: AtomicU8,
    user_paused: AtomicBool,
    quit: AtomicBool,
    /// Auto-reset events: something for the render thread, for the loader thread.
    changed: Owned<HANDLE>,
    requested: Owned<HANDLE>,
    frames: AtomicU64,
    gpu_ms: Mutex<Vec<f32>>,
    next: Mutex<Option<Next>>,
    request: Mutex<Option<Request>>,
    live: Mutex<Live>,
    error: Mutex<Option<String>>,
    report: bool,
}

// SAFETY: the event handles may be used from any thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn mode(&self) -> Mode {
        match self.mode.load(Ordering::Acquire) {
            0 => Mode::Running,
            1 => Mode::Frozen,
            _ => Mode::Covered,
        }
    }

    fn wake_renderer(&self) {
        let _ = unsafe { SetEvent(*self.changed) };
    }

    fn quit(&self) -> bool {
        self.quit.load(Ordering::Acquire)
    }

    /// Progress messages, only in a terminal. In the background they would fill the log.
    fn say(&self, text: impl std::fmt::Display) {
        if self.report {
            println!("{text}");
        }
    }

    /// Hands a wallpaper to the render thread and waits until it is accepted.
    fn show(&self, scene: Scene, folder: Option<PathBuf>, restart: bool) -> Result<(), String> {
        let (accepted, answer) = mpsc::channel();
        let name = scene.settings.name.clone();
        *self.next.lock().unwrap() = Some(Next {
            scene,
            folder: folder.clone(),
            restart,
            accepted,
        });
        self.wake_renderer();
        answer
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| Err("the render thread did not answer".into()))?;
        self.say(format_args!("wallpaper: {name}"));
        let mut live = self.live.lock().unwrap();
        live.name = name;
        live.folder = folder;
        live.note = None;
        Ok(())
    }
}

fn step(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("{what}: {e}")
}

fn event() -> Result<Owned<HANDLE>, String> {
    unsafe { CreateEventW(None, false, false, None).map(|h| Owned::new(h)) }
        .map_err(step("cannot create an event"))
}

pub fn run(options: Options) -> Result<(), String> {
    let server = pipe::Server::open()
        .map_err(step("cannot open the command pipe"))?
        .ok_or("Driftwall is already running. Use driftwall stop first")?;

    let monitor = desktop::primary_monitor().map_err(step("cannot read the primary monitor"))?;
    let layout = desktop::detect().map_err(step("cannot find the desktop window"))?;
    let hwnd = create_window(&layout).map_err(step("cannot create the wallpaper window"))?;
    WINDOW.store(hwnd.0 as isize, Ordering::Release);

    let covered = || !options.no_pause && cover::monitor_is_covered(&monitor);
    let first_mode = if covered() {
        Mode::Covered
    } else {
        Mode::Running
    };
    let shared = Arc::new(Shared {
        mode: AtomicU8::new(first_mode as u8),
        user_paused: AtomicBool::new(false),
        quit: AtomicBool::new(false),
        changed: event()?,
        requested: event()?,
        frames: AtomicU64::new(0),
        gpu_ms: Mutex::default(),
        next: Mutex::default(),
        request: Mutex::default(),
        live: Mutex::default(),
        error: Mutex::default(),
        report: options.report,
    });
    shared.say(format_args!(
        "desktop: {}, {}x{}",
        layout.name(),
        monitor.rect.width(),
        monitor.rect.height()
    ));
    shared.say(if first_mode == Mode::Covered {
        "paused"
    } else {
        "running"
    });

    let renderer = {
        let shared = shared.clone();
        let window = hwnd.0 as isize;
        std::thread::spawn(move || {
            if let Err(e) = render_loop(&shared, window) {
                *shared.error.lock().unwrap() = Some(e);
                post(MSG_STOP);
            }
        })
    };
    {
        let (shared, folder) = (shared.clone(), options.folder.clone());
        std::thread::spawn(move || load_loop(&shared, folder));
    }
    {
        let shared = shared.clone();
        std::thread::spawn(move || server.serve(|question| answer(&shared, question)));
    }

    let hooks = watch_windows();
    let _ = unsafe { SetConsoleCtrlHandler(Some(on_console_stop), true) };
    unsafe {
        // The tolerance lets Windows combine this wake-up with others.
        SetCoalescableTimer(Some(hwnd), TIMER_SAFETY, 1000, None, 250);
        if let Some(s) = options.seconds {
            SetTimer(Some(hwnd), TIMER_END, s * 1000, None);
        }
    }

    let mut meter = Meter::new(options.report, first_mode);
    let mut msg = MSG::default();
    // GetMessage returns 0 for WM_QUIT and -1 for errors; both end the loop.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match (msg.message, msg.wParam.0) {
            (MSG_GPU_READY, _) => desktop::place(hwnd, &layout, &monitor.rect)
                .map_err(step("cannot place the wallpaper window"))?,
            // Without a surface the window would be blank. Show the normal wallpaper.
            (MSG_GPU_RELEASED, _) => {
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            (MSG_STOP, _) | (WM_TIMER, TIMER_END) => break,
            (MSG_CHECK_COVER, _) => {
                // Animations finish shortly after the event, so look twice.
                unsafe { SetTimer(Some(hwnd), TIMER_SETTLE, 300, None) };
                update_mode(&shared, covered(), &mut meter);
            }
            (WM_TIMER, id) => {
                if id == TIMER_SETTLE {
                    let _ = unsafe { KillTimer(Some(hwnd), TIMER_SETTLE) };
                }
                update_mode(&shared, covered(), &mut meter);
            }
            _ => unsafe {
                DispatchMessageW(&msg);
            },
        }
    }

    // Last sample first: afterwards the GPU memory is already released.
    meter.sample(&shared, shared.mode());

    // The surface must be gone before its window.
    shared.quit.store(true, Ordering::Release);
    shared.wake_renderer();
    let _ = renderer.join();
    for hook in hooks {
        let _ = unsafe { UnhookWinEvent(hook) };
    }
    let _ = unsafe { DestroyWindow(hwnd) };
    desktop::repaint(&layout);

    if let Some(e) = shared.error.lock().unwrap().take() {
        return Err(e);
    }
    if let Some(recorder) = meter.recorder {
        println!("visible: {}", recorder.visible);
        println!("paused:  {}", recorder.paused);
    }
    Ok(())
}

/// Turns the counters of the render thread into numbers for people.
struct Meter {
    /// Collects samples without a limit, so only for runs in a terminal.
    recorder: Option<stats::Recorder>,
    frames: u64,
    since: Instant,
}

impl Meter {
    fn new(report: bool, mode: Mode) -> Self {
        Self {
            recorder: report.then(|| stats::Recorder::new(mode != Mode::Running)),
            frames: 0,
            since: Instant::now(),
        }
    }

    fn sample(&mut self, shared: &Shared, mode: Mode) {
        let frames = shared.frames.swap(0, Ordering::Relaxed);
        let gpu_ms = std::mem::take(&mut *shared.gpu_ms.lock().unwrap());
        self.frames += frames;
        {
            let mut live = shared.live.lock().unwrap();
            live.gpu_ms.extend(&gpu_ms);
            let extra = live.gpu_ms.len().saturating_sub(31);
            live.gpu_ms.drain(..extra);
            let time = self.since.elapsed().as_secs_f32();
            if time > 0.9 {
                live.fps = self.frames as f32 / time;
                (self.frames, self.since) = (0, Instant::now());
            }
        }
        if let Some(recorder) = &mut self.recorder {
            recorder.update(frames, gpu_ms, mode != Mode::Running);
        }
    }
}

fn update_mode(shared: &Shared, covered: bool, meter: &mut Meter) {
    let mode = if covered {
        Mode::Covered
    } else if shared.user_paused.load(Ordering::Acquire) {
        Mode::Frozen
    } else {
        Mode::Running
    };
    meter.sample(shared, mode);
    let before = shared.mode();
    if mode != before {
        if (mode == Mode::Running) != (before == Mode::Running) {
            shared.say(if mode == Mode::Running {
                "running"
            } else {
                "paused"
            });
        }
        shared.mode.store(mode as u8, Ordering::Release);
        shared.wake_renderer();
    }
}

/// Answers a command. Runs on the pipe thread.
fn answer(shared: &Shared, question: &Value) -> Value {
    let pause = |on: bool| {
        shared.user_paused.store(on, Ordering::Release);
        post(MSG_CHECK_COVER);
        json!({ "ok": true })
    };
    match question["command"].as_str().unwrap_or_default() {
        "pause" => pause(true),
        "resume" => pause(false),
        "stop" => {
            post(MSG_STOP);
            json!({ "ok": true })
        }
        "status" => status(shared),
        "set" => {
            let folder = PathBuf::from(question["folder"].as_str().unwrap_or_default());
            let (answer, receiver) = mpsc::channel();
            *shared.request.lock().unwrap() = Some(Request { folder, answer });
            let _ = unsafe { SetEvent(*shared.requested) };
            receiver
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| failure("loading the wallpaper took too long"))
        }
        _ => failure("unknown command"),
    }
}

fn failure(error: impl Into<String>) -> Value {
    json!({ "ok": false, "error": error.into() })
}

fn status(shared: &Shared) -> Value {
    let live = shared.live.lock().unwrap();
    let state = if live.name.is_empty() {
        "starting"
    } else if shared.user_paused.load(Ordering::Acquire) {
        "paused"
    } else if shared.mode() == Mode::Covered {
        "paused, the desktop is covered"
    } else {
        "running"
    };
    let mut gpu: Vec<f32> = live.gpu_ms.iter().copied().collect();
    gpu.sort_by(f32::total_cmp);
    let memory = stats::memory();
    json!({
        "ok": true,
        "wallpaper": live.name,
        "folder": live.folder,
        "state": state,
        "fps": live.fps,
        "memory_mb": memory.map(|m| m.in_use_mb()),
        "committed_mb": memory.map(|m| m.committed_mb()),
        "gpu_ms": gpu.get(gpu.len() / 2),
        "note": live.note,
    })
}

/// Notifies about changes in a folder without polling.
struct Watch(HANDLE);

impl Watch {
    fn new(folder: &Path) -> Option<Self> {
        let filter =
            FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE;
        unsafe { FindFirstChangeNotificationW(&HSTRING::from(folder), false, filter) }
            .ok()
            .map(Self)
    }

    /// Waits until the editor is done: no change for a moment.
    /// Returns false when the folder is gone.
    fn settle(&self) -> bool {
        for _ in 0..20 {
            if unsafe { FindNextChangeNotification(self.0) }.is_err() {
                return false;
            }
            if unsafe { WaitForSingleObject(self.0, 150) } != WAIT_OBJECT_0 {
                break;
            }
        }
        true
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = unsafe { FindCloseChangeNotification(self.0) };
    }
}

fn fingerprint(source: &Source) -> u64 {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

fn list(problems: &[Problem]) -> String {
    let lines: Vec<_> = problems.iter().map(Problem::to_string).collect();
    lines.join("\n")
}

/// Loads wallpapers and reloads them when their files change.
fn load_loop(shared: &Shared, folder: Option<PathBuf>) {
    let (mut folder, mut last) = first_wallpaper(shared, folder).unzip();
    let mut watch = folder.as_deref().and_then(Watch::new);
    // Look once more after the watch started, so no edit in between gets lost.
    let mut check_now = folder.is_some();

    while !shared.quit() {
        if !check_now {
            let handles: Vec<_> = [Some(*shared.requested), watch.as_ref().map(|w| w.0)]
                .into_iter()
                .flatten()
                .collect();
            let woken = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if woken == WAIT_OBJECT_0 {
                let Some(request) = shared.request.lock().unwrap().take() else {
                    continue;
                };
                let answer = match set(shared, &request.folder) {
                    Ok((path, print)) => {
                        watch = Watch::new(&path);
                        (folder, last) = (Some(path), Some(print));
                        // Picks up an edit between loading and watching.
                        check_now = true;
                        json!({ "ok": true })
                    }
                    Err(problems) => {
                        let problems: Vec<_> = problems.iter().map(Problem::to_json).collect();
                        json!({ "ok": false, "problems": problems })
                    }
                };
                let _ = request.answer.send(answer);
                continue;
            }
            if !watch.as_ref().is_some_and(Watch::settle) {
                watch = None;
            }
        }
        check_now = false;

        let Some(path) = &folder else { continue };
        let result = Source::read(path).and_then(|source| {
            let print = fingerprint(&source);
            if last == Some(print) {
                return Ok(());
            }
            last = Some(print);
            let scene = loader::compile(&source)?;
            shared
                .show(scene, Some(path.clone()), false)
                .map_err(|e| vec![refused(e)])
        });
        if let Err(problems) = result {
            let text = list(&problems);
            eprintln!("The changed wallpaper has errors, the last working version stays:\n{text}");
            shared.live.lock().unwrap().note = Some(format!("the last change has errors:\n{text}"));
        }
    }
}

fn refused(error: String) -> Problem {
    Problem::new(
        wallpaper::WGSL_FILE,
        0,
        error,
        "Simplify the shader, or run driftwall check for details.",
    )
}

fn set(shared: &Shared, folder: &Path) -> Result<(PathBuf, u64), Vec<Problem>> {
    let folder = wallpaper::local_folder(folder).map_err(|e| {
        vec![Problem::new(
            wallpaper::JSON_FILE,
            0,
            e,
            "Correct the path.",
        )]
    })?;
    let source = Source::read(&folder)?;
    let scene = loader::compile(&source)?;
    shared
        .show(scene, Some(folder.clone()), true)
        .map_err(|e| vec![refused(e)])?;
    state::set_current(&folder);
    Ok((folder, fingerprint(&source)))
}

/// Shows the first wallpaper. Falls back to the built-in one, so that a broken or
/// dangerous wallpaper never keeps Driftwall from starting.
fn first_wallpaper(shared: &Shared, folder: Option<PathBuf>) -> Option<(PathBuf, u64)> {
    let asked = folder.is_some();
    let mut note = None;
    if let Some(path) = folder.or_else(state::current) {
        if !asked && state::suspect().as_deref() == Some(path.as_path()) {
            note = Some(format!(
                "{} was not loaded, because Driftwall or the PC stopped while it was new. Use driftwall set to try it again.",
                path.display()
            ));
        } else {
            match set(shared, &path) {
                Ok(loaded) => return Some(loaded),
                Err(problems) => {
                    note = Some(format!(
                        "{} could not be loaded:\n{}",
                        path.display(),
                        list(&problems)
                    ));
                }
            }
        }
    }
    let shown = loader::compile(&Source::built_in())
        .map_err(|p| list(&p))
        .and_then(|scene| shared.show(scene, None, true));
    if let Err(e) = shown {
        *shared.error.lock().unwrap() = Some(e);
        post(MSG_STOP);
    }
    if let Some(note) = note {
        eprintln!("{note}");
        shared.live.lock().unwrap().note = Some(note);
    }
    None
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

fn render_loop(shared: &Shared, window: isize) -> Result<(), String> {
    let monitor = desktop::primary_monitor().map_err(|e| e.to_string())?;
    let rect = monitor.rect;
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
    let mut pacer = pacing::Pacer::new(30, origin.elapsed());
    let mut clock = pacing::ShaderClock::default();
    let mut trial = state::Trial::new(None, 0);
    let mut scene: Option<Scene> = None;
    let mut gpu: Option<gpu::Gpu> = None;
    // The scene on screen is not the current one yet.
    let mut outdated = false;

    while !shared.quit() {
        let next = shared.next.lock().unwrap().take();
        if let Some(next) = next {
            let accepted = gpu.as_mut().map_or(Ok(()), |g| g.load(&next.scene));
            if accepted.is_ok() {
                trial.pause();
                trial = state::Trial::new(next.folder, next.scene.settings.fps);
                pacer = pacing::Pacer::new(next.scene.settings.fps, origin.elapsed());
                if next.restart {
                    clock = pacing::ShaderClock::default();
                }
                scene = Some(next.scene);
                outdated = true;
            }
            let _ = next.accepted.send(accepted);
        }
        let mode = shared.mode();
        let visible = mode == Mode::Running || mode == Mode::Frozen && (outdated || gpu.is_none());
        let Some(scene) = scene.as_ref().filter(|_| visible) else {
            clock.pause();
            trial.pause();
            // Once the GPU is released, this thread does not wake up at all.
            let limit = match gpu {
                Some(_) if mode == Mode::Covered => RELEASE_AFTER.as_millis() as u32,
                _ => INFINITE,
            };
            if unsafe { WaitForSingleObject(*shared.changed, limit) } == WAIT_TIMEOUT {
                gpu = None;
                clock.rewind_if_long();
                shared.say("gpu released");
                post(MSG_GPU_RELEASED);
            }
            pacer.restart(origin.elapsed());
            continue;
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
        trial.before_frame();
        let opened = gpu.is_none();
        let gpu = match &mut gpu {
            Some(gpu) => gpu,
            None => {
                let size = [rect.width() as u32, rect.height() as u32];
                let output = gpu::Output::Window(HWND(window as *mut _));
                let new = gpu::Gpu::new(output, monitor.handle, size, scene)
                    .inspect_err(|_| trial.pause())?;
                shared.say(format_args!(
                    "gpu: {}, ready in {:?}",
                    new.adapter,
                    origin.elapsed() - now
                ));
                gpu.insert(new)
            }
        };
        let inputs = gpu::Inputs {
            mouse: mouse_in(&rect),
            time: clock.tick(now, scene.settings.speed),
        };
        match gpu.render(&inputs) {
            Ok(ms) => shared.gpu_ms.lock().unwrap().extend(ms),
            Err(e) if gpu.hung() => {
                trial.failed();
                return Err(format!(
                    "the wallpaper {} took too long and was stopped by Windows. It is not loaded again automatically ({e})",
                    scene.settings.name
                ));
            }
            Err(e) => {
                trial.pause();
                return Err(e);
            }
        }
        trial.after_frame();
        outdated = false;
        shared.frames.fetch_add(1, Ordering::Relaxed);
        if opened {
            // Shown only now, so that the window is never blank.
            post(MSG_GPU_READY);
        }
    }
    trial.pause();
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

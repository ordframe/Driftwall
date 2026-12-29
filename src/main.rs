//! The command line. The wallpaper itself runs in `app`.

mod app;
mod cover;
mod desktop;
mod gpu;
mod loader;
mod pacing;
mod pipe;
mod rules;
mod shader;
mod state;
mod stats;
mod wallpaper;

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

use loader::Scene;
use wallpaper::Problem;

const HELP: &str = "\
Driftwall, a live wallpaper engine

driftwall run [folder]        start in the background
driftwall set <folder>        check a wallpaper, then use it
driftwall check <folder>      validate it and measure its GPU cost
driftwall pause | resume | stop
driftwall status              wallpaper, state, fps, memory, GPU time

Options
  --json                      machine-readable output, for all commands except run --here
  --here                      run in this terminal and print the cost at the end
  --seconds N                 like --here, stop after N seconds
  --no-pause                  like --here, keep drawing while covered (for measuring)";

/// Hidden command of the background process.
const BACKGROUND: &str = "background";
/// Above this a wallpaper is noticeable on weak PCs.
const SLOW_MS: f32 = 2.0;

struct Args {
    command: String,
    folder: Option<PathBuf>,
    json: bool,
    here: bool,
    options: app::Options,
}

fn parse(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Args, String> {
    let mut a = Args {
        command: String::new(),
        folder: None,
        json: false,
        here: false,
        options: app::Options::default(),
    };
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--json") => a.json = true,
            Some("--here") => a.here = true,
            Some("--no-pause") => (a.here, a.options.no_pause) = (true, true),
            Some("--seconds") => {
                let seconds = args
                    .next()
                    .and_then(|v| v.to_str()?.parse().ok())
                    .filter(|s| (1..=86_400).contains(s));
                a.options.seconds =
                    Some(seconds.ok_or("--seconds needs a number from 1 to 86400")?);
                a.here = true;
            }
            Some("--help" | "-h" | "/?") => a.command = "help".into(),
            Some(option) if option.starts_with("--") => {
                return Err(format!("unknown option {option}"));
            }
            Some(command) if a.command.is_empty() => a.command = command.into(),
            _ if a.folder.is_none() => a.folder = Some(arg.into()),
            _ => return Err("too many arguments. Put a path with spaces in quotes".into()),
        }
    }
    if a.command.is_empty() {
        a.command = if a.here { "run" } else { "help" }.into();
    }
    let takes_folder = ["run", "set", "check", BACKGROUND].contains(&a.command.as_str());
    if a.folder.is_some() && !takes_folder {
        return Err(format!("{} takes no folder", a.command));
    }
    if a.here && a.command != "run" {
        return Err("--here, --seconds and --no-pause only work with run".into());
    }
    Ok(a)
}

fn main() -> ExitCode {
    // The helper gets untrusted input and nothing else.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == loader::COMMAND)
    {
        return loader::helper();
    }
    let args = match parse(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("driftwall: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    let json = args.json;
    let answer = match execute(args) {
        Ok(None) => return ExitCode::SUCCESS,
        Ok(Some(answer)) => answer,
        Err(e) => json!({ "ok": false, "error": e }),
    };
    let ok = answer["ok"] == true;
    let text = if json {
        format!("{answer:#}")
    } else {
        describe(&answer)
    };
    if ok || json {
        println!("{text}");
    } else {
        eprintln!("{text}");
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Returns the answer to print, or `None` when everything is already said.
fn execute(args: Args) -> Result<Option<Value>, String> {
    let folder = args
        .folder
        .as_deref()
        .map(wallpaper::local_folder)
        .transpose()?;
    let needs_folder = || {
        folder
            .clone()
            .ok_or(format!("{} needs the folder of a wallpaper", args.command))
    };
    match args.command.as_str() {
        "help" => {
            println!("{HELP}");
            Ok(None)
        }
        BACKGROUND => app::run(app::Options {
            folder,
            ..Default::default()
        })
        .map(|()| None),
        "run" if args.here => app::run(app::Options {
            folder,
            report: true,
            ..args.options
        })
        .map(|()| None),
        "run" => match (pipe::ask(&pipe::command("status"))?, folder) {
            (None, folder) => start(folder.as_deref()).map(Some),
            (Some(_), Some(folder)) => set(&folder).map(Some),
            (Some(status), None) => Ok(Some(status)),
        },
        "check" => Ok(Some(check(&needs_folder()?).0)),
        "set" => set(&needs_folder()?).map(Some),
        name @ ("pause" | "resume" | "stop" | "status") => {
            let answer = pipe::ask(&pipe::command(name))?;
            let mut answer =
                answer.ok_or("Driftwall is not running. Start it with driftwall run")?;
            if name == "stop" {
                wait_for_end()?;
            }
            if name != "status" {
                let done = match name {
                    "pause" => "Paused.",
                    "resume" => "Resumed.",
                    _ => "Stopped.",
                };
                answer["message"] = done.into();
            }
            Ok(Some(answer))
        }
        name => Err(format!("unknown command {name}\n\n{HELP}")),
    }
}

/// Validates a wallpaper and measures it on the primary monitor's GPU.
fn check(folder: &Path) -> (Value, bool) {
    let scene = match loader::load(folder) {
        Ok(scene) => scene,
        Err(problems) => {
            let list: Vec<_> = problems.iter().map(Problem::to_json).collect();
            return (json!({ "ok": false, "problems": list }), false);
        }
    };
    let mut answer = json!({ "ok": true, "wallpaper": scene.settings.name });
    match measure(&scene) {
        Ok((ms, [width, height], adapter)) => {
            answer["gpu_ms"] = ms.into();
            answer["render_size"] = json!([width, height]);
            answer["gpu"] = adapter.into();
            if ms > SLOW_MS {
                answer["warning"] = format!(
                    "{ms:.1} ms per frame is a lot. Lower renderScale, or use fewer loop iterations and noise calls."
                )
                .into();
            }
        }
        Err(e) => answer["warning"] = format!("The GPU cost was not measured: {e}").into(),
    }
    (answer, true)
}

fn measure(scene: &Scene) -> Result<(f32, [u32; 2], String), String> {
    let monitor = desktop::primary_monitor().map_err(|e| e.to_string())?;
    let size = [monitor.rect.width() as u32, monitor.rect.height() as u32];
    let mut gpu = gpu::Gpu::new(gpu::Output::Texture, monitor.handle, size, scene)?;
    let ms = gpu.measure(120)?;
    Ok((ms, gpu.size, gpu.adapter.clone()))
}

fn set(folder: &Path) -> Result<Value, String> {
    let (mut result, good) = check(folder);
    if !good {
        return Ok(result);
    }
    let question = json!({ "command": "set", "folder": folder });
    let answer = match pipe::ask(&question)? {
        Some(answer) => answer,
        None => start(Some(folder))?,
    };
    if answer["ok"] != true {
        return Ok(answer);
    }
    result["note"] = answer["note"].clone();
    result["message"] = "It is your wallpaper now.".into();
    Ok(result)
}

/// Starts the background process and waits until its wallpaper is loaded.
fn start(folder: Option<&Path>) -> Result<Value, String> {
    let failed = |e: std::io::Error| format!("cannot start the background process: {e}");
    let exe = std::env::current_exe().map_err(failed)?;
    // Otherwise the background process would keep the caller's pipes open, and
    // something like `$x = driftwall run` would wait forever.
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        let _ =
            unsafe { SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) };
    }
    let mut command = Command::new(&exe);
    command
        .arg(BACKGROUND)
        .args(folder)
        // Its working folder cannot be deleted, so it must not be the user's.
        .current_dir(exe.parent().unwrap_or(Path::new("C:\\")))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(state::log().map_or(Stdio::null(), Stdio::from))
        .creation_flags(DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0);
    let mut child = command.spawn().map_err(failed)?;

    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
        if ended(&mut child) {
            return Err(format!(
                "the background process ended: {}",
                state::log_tail()
            ));
        }
        if let Some(status) = pipe::ask(&pipe::command("status"))?
            && status["state"] != "starting"
        {
            let mut status = status;
            status["message"] = "Driftwall runs in the background.".into();
            return Ok(status);
        }
    }
    Err("the background process did not become ready within 20 seconds".into())
}

fn ended(child: &mut Child) -> bool {
    !matches!(child.try_wait(), Ok(None))
}

fn wait_for_end() -> Result<(), String> {
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(50));
        if pipe::ask(&pipe::command("status")).ok().flatten().is_none() {
            return Ok(());
        }
    }
    Err("the background process did not stop within 5 seconds".into())
}

/// The same answer for people.
fn describe(answer: &Value) -> String {
    let mut lines = Vec::new();
    let text = |key: &str| answer[key].as_str().map(str::to_string);
    if let Some(list) = answer["problems"].as_array() {
        lines.extend(list.iter().map(|p| Problem::from_json(p).to_string()));
    }
    if let Some(e) = text("error") {
        lines.push(format!("driftwall: {e}"));
    }
    if let Some(name) = text("wallpaper") {
        let folder = text("folder").map_or(String::new(), |f| format!(" ({f})"));
        lines.push(format!("wallpaper  {name}{folder}"));
    }
    if let Some(state) = text("state") {
        lines.push(format!("state      {state}"));
        lines.push(format!(
            "fps        {:.1}",
            answer["fps"].as_f64().unwrap_or(0.0)
        ));
    }
    if let (Some(used), Some(committed)) = (
        answer["memory_mb"].as_f64(),
        answer["committed_mb"].as_f64(),
    ) {
        lines.push(format!(
            "memory     {used:.1} MB in use, {committed:.1} MB committed"
        ));
    }
    if let Some(ms) = answer["gpu_ms"].as_f64() {
        let size = match answer["render_size"].as_array().map(Vec::as_slice) {
            Some([w, h]) => format!(" at {w}x{h}"),
            _ => String::new(),
        };
        let gpu = text("gpu").map_or(String::new(), |g| format!(" on {g}"));
        lines.push(format!("gpu time   {ms:.2} ms per frame{size}{gpu}"));
    }
    for key in ["warning", "note"] {
        lines.extend(text(key).map(|t| format!("{key}: {t}")));
    }
    lines.extend(text("message"));
    let mut all = lines.join("\n");
    // Names and paths come from outside. Keep control codes out of the terminal.
    all.retain(|c| c == '\n' || !c.is_control());
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPT: &str = include_str!("../wallpapers/AGENTS.md");

    fn prompt_block(language: &str) -> String {
        let text = PROMPT.replace("\r\n", "\n");
        let start = format!("```{language}\n");
        let from = text.find(&start).expect("block is missing") + start.len();
        let len = text[from..].find("```").expect("block never ends");
        text[from..from + len].to_string()
    }

    #[test]
    fn the_example_from_the_prompt_is_the_built_in_wallpaper() {
        let built_in = wallpaper::Source::built_in();
        assert_eq!(prompt_block("wgsl"), built_in.wgsl.replace("\r\n", "\n"));
        let mut prompt = wallpaper::Settings::parse(&prompt_block("json")).unwrap();
        prompt.author = "Ordframe".into();
        assert_eq!(prompt, wallpaper::Settings::parse(&built_in.json).unwrap());
    }

    fn args(line: &str) -> Result<Args, String> {
        parse(line.split_whitespace().map(Into::into))
    }

    #[test]
    fn commands_are_parsed() {
        let a = args("check --json some/folder").unwrap();
        assert!(a.command == "check" && a.json && a.folder.is_some());
        let a = args("--seconds 5").unwrap();
        assert!(a.command == "run" && a.here && a.options.seconds == Some(5));
        assert_eq!(args("").unwrap().command, "help");
    }

    #[test]
    fn wrong_arguments_are_refused() {
        for line in [
            "run --seconds",
            "run --seconds 0",
            "stop x",
            "set a b",
            "--what",
            "set a --here",
        ] {
            assert!(args(line).is_err(), "{line}");
        }
    }

    #[test]
    fn output_contains_no_control_codes() {
        let text = describe(&json!({ "ok": true, "wallpaper": "a\u{1b}[2J" }));
        assert!(!text.contains('\u{1b}'));
    }
}

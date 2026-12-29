//! Compiles wallpapers in a helper process.
//!
//! Compiling is the risky part of an untrusted wallpaper: it runs large parsers
//! and compilers on foreign text. The helper has a time and a memory limit. If it
//! crashes or hangs, the running wallpaper does not notice.

use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{Owned, PCWSTR};

use crate::shader;
use crate::wallpaper::{Problem, Settings, Source, WGSL_FILE};

const TIME_LIMIT: Duration = Duration::from_secs(10);
const MEMORY_LIMIT: usize = 512 * 1024 * 1024;
const OUTPUT_LIMIT: u64 = 8 * 1024 * 1024;

/// Hidden command of the helper process.
pub const COMMAND: &str = "compile-stdin";

/// Everything the renderer needs. Contains no text from the shader any more.
#[derive(Clone)]
pub struct Scene {
    pub settings: Settings,
    pub vertex: Vec<u8>,
    pub pixel: Vec<u8>,
}

pub fn compile(source: &Source) -> Result<Scene, Vec<Problem>> {
    // Wrong settings need no helper.
    let settings = Settings::parse(&source.json);
    let shaders = compile_in_helper(&source.wgsl);
    match (settings, shaders) {
        (Ok(settings), Ok((vertex, pixel))) => Ok(Scene {
            settings,
            vertex,
            pixel,
        }),
        (settings, shaders) => Err([settings.err(), shaders.err()]
            .into_iter()
            .flatten()
            .flatten()
            .collect()),
    }
}

/// Vertex and pixel shader.
type Shaders = (Vec<u8>, Vec<u8>);

fn compile_in_helper(wgsl: &str) -> Result<Shaders, Vec<Problem>> {
    let failed = |message: String, fix: &str| vec![Problem::new(WGSL_FILE, 0, message, fix)];
    let internal = |e: String| {
        failed(
            format!("the compiler could not be started: {e}"),
            "This is not a mistake in the wallpaper. Try again.",
        )
    };

    let mut child = std::env::current_exe()
        .and_then(|exe| {
            Command::new(exe)
                .arg(COMMAND)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW.0)
                .spawn()
        })
        .map_err(|e| internal(e.to_string()))?;
    // The helper waits for its input, so it does nothing before the limits apply.
    // Closing the job also ends the helper, whatever happens here.
    let job = match limit(HANDLE(child.as_raw_handle())) {
        Ok(job) => job,
        Err(e) => {
            let _ = child.kill();
            return Err(internal(e.to_string()));
        }
    };

    let (mut input, output) = (child.stdin.take(), child.stdout.take());
    let (sender, receiver) = mpsc::channel();
    let text = wgsl.to_string();
    std::thread::spawn(move || {
        if let Some(input) = &mut input {
            let _ = input.write_all(text.as_bytes());
        }
        drop(input);
        let mut answer = Vec::new();
        if let Some(output) = output {
            let _ = output.take(OUTPUT_LIMIT).read_to_end(&mut answer);
        }
        let _ = sender.send(answer);
    });
    let answer = receiver.recv_timeout(TIME_LIMIT);
    drop(job);
    let _ = child.wait();

    let Ok(answer) = answer else {
        return Err(failed(
            format!(
                "compiling took longer than {} seconds",
                TIME_LIMIT.as_secs()
            ),
            "Simplify the shader: fewer helper calls, shorter expressions.",
        ));
    };
    decode(&answer).unwrap_or_else(|| {
        Err(failed(
            "the shader compiler crashed or needed too much memory".into(),
            "Simplify the shader: fewer helper calls, smaller arrays, shorter expressions.",
        ))
    })
}

fn limit(process: HANDLE) -> windows::core::Result<Owned<HANDLE>> {
    let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
            LimitFlags: JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            ActiveProcessLimit: 1,
            ..Default::default()
        },
        ProcessMemoryLimit: MEMORY_LIMIT,
        ..Default::default()
    };
    unsafe {
        let job = Owned::new(CreateJobObjectW(None, PCWSTR::null())?);
        SetInformationJobObject(
            *job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(*job, process)?;
        Ok(job)
    }
}

/// The helper process: WGSL in, one line of JSON and the bytecode out.
pub fn helper() -> ExitCode {
    let mut source = String::new();
    if std::io::stdin().read_to_string(&mut source).is_err() {
        return ExitCode::FAILURE;
    }
    let vertex = shader::compile_vertex().unwrap_or_default();
    let mut answer = Vec::new();
    match shader::compile_wallpaper(&source) {
        Ok(pixel) => {
            let head = json!({ "vertex": vertex.len(), "pixel": pixel.len() });
            answer.extend(format!("{head}\n").into_bytes());
            answer.extend(vertex);
            answer.extend(pixel);
        }
        Err(problems) => {
            let list: Vec<_> = problems.iter().take(20).map(Problem::to_json).collect();
            answer.extend(format!("{}\n", json!({ "problems": list })).into_bytes());
        }
    }
    match std::io::stdout().write_all(&answer) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

/// `None` when the answer is incomplete.
fn decode(answer: &[u8]) -> Option<Result<Shaders, Vec<Problem>>> {
    let end = answer.iter().position(|&b| b == b'\n')?;
    let head: Value = serde_json::from_slice(&answer[..end]).ok()?;
    if let Some(list) = head["problems"].as_array() {
        return Some(Err(list.iter().map(Problem::from_json).collect()));
    }
    let size = |key: &str| head[key].as_u64().filter(|&n| n > 0).map(|n| n as usize);
    let (vertex, pixel) = (size("vertex")?, size("pixel")?);
    let code = &answer[end + 1..];
    (code.len() == vertex.checked_add(pixel)?)
        .then(|| Ok((code[..vertex].to_vec(), code[vertex..].to_vec())))
}

/// Reads and compiles a folder.
pub fn load(folder: &Path) -> Result<Scene, Vec<Problem>> {
    compile(&Source::read(folder)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_decoded() {
        let good = [b"{\"vertex\":2,\"pixel\":1}\n".as_slice(), &[1, 2, 3]].concat();
        assert_eq!(decode(&good), Some(Ok((vec![1, 2], vec![3]))));
        let problem = Problem::new("a", 3, "b", "c");
        let bad = format!("{}\n", json!({ "problems": [problem.to_json()] }));
        assert_eq!(decode(bad.as_bytes()), Some(Err(vec![problem])));
    }

    #[test]
    fn incomplete_answers_are_refused() {
        let huge = format!("{{\"vertex\":{},\"pixel\":1}}\n", u64::MAX);
        for answer in [
            "",
            "{}\n",
            "x\n",
            "{\"vertex\":2,\"pixel\":1}\nab",
            huge.as_str(),
        ] {
            assert_eq!(decode(answer.as_bytes()), None, "{answer}");
        }
    }
}

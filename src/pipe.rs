//! How the commands talk to the background process: a named pipe that only the
//! current user can open. One line of JSON goes in, one line comes back.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::FromRawHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, Owned, PWSTR, Result};

const MESSAGE_LIMIT: u64 = 256 * 1024;

fn user_sid() -> Result<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let token = Owned::new(token);
        // Large enough for every SID, and aligned for the struct in front of it.
        let mut buffer = [0u64; 32];
        let mut length = 0;
        GetTokenInformation(
            *token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut length,
        )?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = text.to_hstring().to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid)
    }
}

fn pipe_name() -> Result<String> {
    Ok(format!(r"\\.\pipe\driftwall-{}", user_sid()?))
}

/// Also serves as the lock for "one background process per user".
pub struct Server(Owned<HANDLE>);

// SAFETY: a pipe handle may be used from any thread.
unsafe impl Send for Server {}

impl Server {
    /// `None` when another Driftwall already runs.
    pub fn open() -> Result<Option<Self>> {
        // Full access for this user, nothing for anyone else.
        let rights = HSTRING::from(format!("D:P(A;;GA;;;{})", user_sid()?));
        unsafe {
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &rights,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: false.into(),
            };
            let pipe = CreateNamedPipeW(
                &HSTRING::from(pipe_name()?),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                Some(&attributes),
            );
            let error = GetLastError();
            LocalFree(Some(HLOCAL(descriptor.0)));
            if !pipe.is_invalid() {
                return Ok(Some(Self(Owned::new(pipe))));
            }
            match error {
                ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY => Ok(None),
                e => Err(e.into()),
            }
        }
    }

    /// Answers one command after the other. Sleeps in between, without a timer.
    pub fn serve(self, answer: impl Fn(&Value) -> Value) {
        loop {
            let connected = unsafe { ConnectNamedPipe(*self.0, None) };
            if connected.is_err_and(|e| e.code() != ERROR_PIPE_CONNECTED.to_hresult()) {
                // Must not turn into a busy loop when something is broken.
                std::thread::sleep(Duration::from_millis(500));
            }
            // SAFETY: the pipe stays open, the file never closes the handle.
            let mut file = ManuallyDrop::new(unsafe { File::from_raw_handle(self.0.0) });
            if let Ok(question) = read_line(&mut *file) {
                let _ = writeln!(*file, "{}", answer(&question)).and_then(|()| file.sync_all());
            }
            let _ = unsafe { DisconnectNamedPipe(*self.0) };
        }
    }
}

fn read_line(from: impl Read) -> io::Result<Value> {
    let mut line = String::new();
    BufReader::new(from.take(MESSAGE_LIMIT)).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

/// Sends one command. `None` when no background process runs.
pub fn ask(question: &Value) -> std::result::Result<Option<Value>, String> {
    let name = pipe_name().map_err(|e| e.to_string())?;
    let start = Instant::now();
    let mut pipe = loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            // The other side may learn who we are, but not act in our name.
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(&name);
        match opened {
            Ok(pipe) => break pipe,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            // It is answering someone else.
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                    && start.elapsed() < Duration::from_secs(20) =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("cannot reach the background process: {e}")),
        }
    };
    writeln!(pipe, "{question}")
        .and_then(|()| read_line(&mut pipe))
        .map(Some)
        .map_err(|e| format!("the background process did not answer: {e}"))
}

pub fn command(name: &str) -> Value {
    json!({ "command": name })
}

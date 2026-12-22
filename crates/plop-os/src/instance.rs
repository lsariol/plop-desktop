//! One Plop at a time: a named mutex decides who is first, and a named pipe reaches it.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::HSTRING;

const LONGEST_LINE: u64 = 4096;
const BUFFER: u32 = 4096;
/// The first instance needs a moment before it listens, longer while Windows is still starting.
const PATIENCE: Duration = Duration::from_secs(10);

/// Held for as long as this process is the only instance.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own, and isn't used after this.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The mutex's name, which belongs to this sign-in to Windows.
fn mutex(name: &str) -> HSTRING {
    HSTRING::from(format!(r"Local\{name}"))
}

/// The pipe's name. Pipes are shared by the whole PC, so it holds the number of this sign-in.
fn pipe(name: &str) -> String {
    let mut session = 0;
    // SAFETY: the pointer is valid. If the call fails, the number stays 0.
    let _ = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    format!(r"\\.\pipe\{name}-{session}")
}

/// Becomes the only instance, or answers none if another one runs. A Plop that restarts waits
/// this long for the old one to be gone.
pub fn claim(name: &str, wait: Duration) -> Option<Instance> {
    let until = Instant::now() + wait;
    loop {
        // SAFETY: the name ends in a zero.
        let (handle, exists) = unsafe {
            let handle = CreateMutexW(None, false, &mutex(name)).ok()?;
            (handle, GetLastError() == ERROR_ALREADY_EXISTS)
        };
        let instance = Instance(handle);
        if !exists {
            return Some(instance);
        }
        drop(instance);
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn is_running(name: &str) -> bool {
    // SAFETY: the name ends in a zero, and the handle is closed at once.
    unsafe {
        OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &mutex(name))
            .map(|handle| drop(Instance(handle)))
            .is_ok()
    }
}

/// Answers one line per connection, on its own thread.
pub fn serve(name: &str, answer: impl Fn(&str) -> String + Send + 'static) -> io::Result<()> {
    // SAFETY: the name ends in a zero.
    let handle = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(pipe(name)),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            BUFFER,
            BUFFER,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle was just made, and only this file owns it.
    let pipe = unsafe { File::from_raw_handle(handle.0) };
    std::thread::Builder::new()
        .name("commands".into())
        .spawn(move || answer_forever(pipe, answer))?;
    Ok(())
}

fn answer_forever(mut pipe: File, answer: impl Fn(&str) -> String) {
    loop {
        let handle = HANDLE(pipe.as_raw_handle());
        // SAFETY: the handle stays open as long as `pipe`.
        let connected = unsafe {
            ConnectNamedPipe(handle, None).is_ok() || GetLastError() == ERROR_PIPE_CONNECTED
        };
        if !connected {
            // Most likely the other side is gone already. Freeing the pipe lets the next one in.
            // SAFETY: as above.
            if unsafe { DisconnectNamedPipe(handle) }.is_err() {
                std::thread::sleep(Duration::from_secs(1));
            }
            continue;
        }
        let mut line = String::new();
        if BufReader::new((&pipe).take(LONGEST_LINE))
            .read_line(&mut line)
            .is_ok()
        {
            let _ = writeln!(pipe, "{}", answer(line.trim()));
            // Waits until the other side has read it.
            let _ = pipe.sync_all();
        }
        // SAFETY: as above.
        let _ = unsafe { DisconnectNamedPipe(handle) };
    }
}

/// Sends the running instance one line and returns its answer. It also passes on the right to
/// bring a window to the front, which Windows gives to the program a person just started.
pub fn send(name: &str, line: &str) -> io::Result<String> {
    let path = pipe(name);
    let until = Instant::now() + PATIENCE;
    let mut pipe = loop {
        match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(pipe) => break pipe,
            // The other instance is answering someone else, or has only just started.
            Err(e)
                if Instant::now() < until
                    && (e.kind() == io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(ERROR_PIPE_BUSY.0.cast_signed())) =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    };
    let mut process = 0;
    // SAFETY: the handle is open and the pointer valid.
    unsafe {
        if GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut process).is_ok() {
            let _ = AllowSetForegroundWindow(process);
        }
    }
    writeln!(pipe, "{line}")?;
    let mut answer = String::new();
    BufReader::new(pipe).read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_instance_runs_and_the_second_reaches_it() {
        let name = format!("plop-test-{}", std::process::id());
        assert!(!is_running(&name));
        let first = claim(&name, Duration::ZERO).unwrap();
        assert!(is_running(&name));
        assert!(claim(&name, Duration::ZERO).is_none());

        serve(&name, |line| format!("got {line}")).unwrap();
        assert_eq!(send(&name, "open").unwrap(), "got open");
        assert_eq!(send(&name, "again").unwrap(), "got again");

        // Those that leave without a word don't keep the next one out.
        for _ in 0..50 {
            let path = pipe(&name);
            let _ = OpenOptions::new().read(true).write(true).open(path);
        }
        assert_eq!(send(&name, "still there").unwrap(), "got still there");

        let waiting = std::thread::spawn({
            let name = name.clone();
            move || claim(&name, Duration::from_secs(5)).is_some()
        });
        std::thread::sleep(Duration::from_millis(100));
        drop(first);
        assert!(waiting.join().unwrap());
    }
}

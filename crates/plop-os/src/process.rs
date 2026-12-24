//! This process: what may enter it, how much memory it has, and what happens when it crashes.

use std::io;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::process::Child;
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentProcess, ProcessExtensionPointDisablePolicy, SetProcessMitigationPolicy,
    TerminateProcess,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW,
};
use windows::core::HSTRING;

/// Keeps other programs' window hooks out of this process. Some overlays, such as a sound
/// driver's, hold on to the graphics card and make every opened window leak about 40 MB.
/// It must run before anything draws.
pub fn keep_overlays_out() -> io::Result<()> {
    // `DisableExtensionPoints`, the policy's first bit.
    let flags = 1u32;
    // SAFETY: the policy is one 32-bit value.
    unsafe {
        SetProcessMitigationPolicy(
            ProcessExtensionPointDisablePolicy,
            (&raw const flags).cast(),
            size_of::<u32>(),
        )
    }
    .map_err(io::Error::from)
}

/// The memory only this process uses, in bytes.
pub fn private_bytes() -> io::Result<u64> {
    let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>();
    // SAFETY: the larger structure starts with the smaller one, and its size says which it is.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut memory).cast::<PROCESS_MEMORY_COUNTERS>(),
            u32::try_from(size).expect("it's small"),
        )
    }?;
    Ok(memory.PrivateUsage as u64)
}

/// How long nobody has used the mouse or keyboard.
pub fn idle_time() -> Duration {
    let mut last = LASTINPUTINFO {
        cbSize: u32::try_from(size_of::<LASTINPUTINFO>()).expect("it's small"),
        dwTime: 0,
    };
    // SAFETY: the structure knows its size.
    let (known, now) = unsafe { (GetLastInputInfo(&mut last).as_bool(), GetTickCount()) };
    if !known {
        return Duration::ZERO;
    }
    // Both count milliseconds since Windows started and begin again after 49 days.
    Duration::from_millis(now.wrapping_sub(last.dwTime).into())
}

/// Says something in a plain window of Windows' own, for when Plop can't draw one. It waits
/// until the person has closed it.
pub fn tell_plainly(title: &str, words: &str) {
    // SAFETY: both texts end in a zero.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(words),
            &HSTRING::from(title),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
        );
    }
}

/// Ends the process it holds when it's dropped, or when this process ends in any way.
pub struct Leash {
    _job: OwnedHandle,
}

impl Leash {
    /// Asking for more memory than `most` bytes fails in the held process.
    pub fn hold(child: &Child, most: usize) -> io::Result<Self> {
        // SAFETY: a new job without a name, which `OwnedHandle` closes.
        let job = unsafe { OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY;
        limits.JobMemoryLimit = most;
        let handle = HANDLE(job.as_raw_handle());
        // SAFETY: both handles are open, and the limits have the size they're said to have.
        unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )?;
            AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle()))?;
        }
        Ok(Self { _job: job })
    }
}

static ON_CRASH: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Runs `then` when the process crashes outside Rust's own checks, such as in a graphics driver.
/// The process ends right after, without a message from Windows.
pub fn on_crash(then: impl Fn() + Send + Sync + 'static) {
    if ON_CRASH.set(Box::new(then)).is_ok() {
        // SAFETY: `crashed` has the signature Windows expects and stays for as long as the process.
        unsafe { SetUnhandledExceptionFilter(Some(crashed)) };
    }
}

unsafe extern "system" fn crashed(_: *const EXCEPTION_POINTERS) -> i32 {
    /// Ends the process.
    const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
    if let Some(then) = ON_CRASH.get() {
        then();
    }
    EXCEPTION_EXECUTE_HANDLER
}

/// Ends this process at once, without cleaning up. After a crash, cleaning up could hang.
pub fn end_now() -> ! {
    // SAFETY: the handle always means this process.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 1) };
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_itself() {
        assert!(private_bytes().unwrap() > 100_000);
        assert!(idle_time() < Duration::from_secs(50 * 24 * 3600));
    }

    #[test]
    fn a_held_process_ends_with_its_leash() {
        let mut child = std::process::Command::new("cmd")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let leash = Leash::hold(&child, 200 << 20).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        drop(leash);
        child.wait().unwrap();
    }

    /// Starts this same test in a second process, which crashes the way a driver would.
    #[test]
    fn a_crash_is_noticed_before_the_process_ends() {
        const NOTE: &str = "PLOP_TEST_CRASH_NOTE";
        if let Some(note) = std::env::var_os(NOTE) {
            on_crash(move || std::fs::write(&note, "crashed").unwrap());
            // SAFETY: none of the arguments are pointers. This raises an access violation.
            unsafe {
                windows::Win32::System::Diagnostics::Debug::RaiseException(0xC000_0005, 0, None)
            };
            unreachable!("the exception ends the process");
        }
        let note = std::env::temp_dir().join(format!("plop-test-crash-{}", std::process::id()));
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["a_crash_is_noticed", "--test-threads=1"])
            .env(NOTE, &note)
            .output()
            .unwrap()
            .status;
        assert!(!status.success());
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "crashed");
        std::fs::remove_file(note).unwrap();
    }
}

//! The few Windows calls the daemon needs besides the window itself.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, path::Path, process::Command};

type Handle = *mut c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AttachConsole(process: u32) -> i32;
    fn FreeConsole() -> i32;
    fn CreateEventW(security: *const c_void, manual: i32, state: i32, name: *const u16) -> Handle;
    fn SetEvent(event: Handle) -> i32;
    fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
    fn GetLastError() -> u32;
    fn FileTimeToLocalFileTime(utc: *const [u32; 2], local: *mut [u32; 2]) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(owner: Handle, text: *const u16, caption: *const u16, flags: u32) -> i32;
    fn AllowSetForegroundWindow(process: u32) -> i32;
    fn SetTimer(window: Handle, id: usize, ms: u32, callback: TimerProc) -> usize;
}

type TimerProc = unsafe extern "system" fn(Handle, u32, usize, u32);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// MARK: - Console

static IN_CONSOLE: AtomicBool = AtomicBool::new(false);

/// We are a windowed program; this lets --pair and --help print where they were typed.
pub fn join_console() {
    const PARENT: u32 = u32::MAX;
    IN_CONSOLE.store(unsafe { AttachConsole(PARENT) } != 0, Ordering::Relaxed);
}

/// Keeps closing the terminal from ending the daemon.
pub fn leave_console() {
    unsafe { FreeConsole() };
    IN_CONSOLE.store(false, Ordering::Relaxed);
}

/// Shows a fatal error when there is no console to read it in.
pub fn alert(text: &str) {
    const ERROR_ICON: u32 = 0x10;
    if !IN_CONSOLE.load(Ordering::Relaxed) {
        let (text, caption) = (wide(text), wide("ClipSync"));
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), ERROR_ICON) };
    }
}

// MARK: - Single instance

static WAKE_UP: OnceLock<usize> = OnceLock::new();

/// Returns false if the daemon already runs in this session, after asking it to show its window.
pub fn claim_single_instance(show_the_other: bool) -> bool {
    const ALREADY_EXISTS: u32 = 183;
    const ANY_PROCESS: u32 = u32::MAX;
    let name = wide(r"Local\ClipSync.ShowWindow");
    // The handle stays open for as long as we run: it is what marks us as running.
    let (event, exists) = unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        (event, GetLastError() == ALREADY_EXISTS)
    };
    if !event.is_null() && exists {
        if show_the_other {
            unsafe {
                AllowSetForegroundWindow(ANY_PROCESS);
                SetEvent(event);
            }
        }
        return false;
    }
    let _ = WAKE_UP.set(event as usize);
    true
}

/// Whether the program was started once more since the last call.
pub fn was_started_again() -> bool {
    WAKE_UP
        .get()
        .is_some_and(|&event| event != 0 && unsafe { WaitForSingleObject(event as Handle, 0) } == 0)
}

/// Calls `callback` on this thread, from its message loop.
pub fn every(ms: u32, callback: TimerProc) {
    unsafe { SetTimer(std::ptr::null_mut(), 0, ms, callback) };
}

// MARK: - Time

/// Seconds since midnight, and the number of the day, in local time.
pub fn local_time(t: SystemTime) -> (u64, u64) {
    const EPOCH_DIFFERENCE: u64 = 11_644_473_600; // 1601 to 1970
    let utc = (t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs() + EPOCH_DIFFERENCE) * 10_000_000;
    let (utc, mut local) = ([utc as u32, (utc >> 32) as u32], [0u32; 2]);
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
        local = utc;
    }
    let secs = (u64::from(local[0]) | u64::from(local[1]) << 32) / 10_000_000;
    (secs % 86_400, secs / 86_400)
}

// MARK: - Explorer

fn explorer(arg: impl AsRef<std::ffi::OsStr>) {
    use std::os::windows::process::CommandExt;
    let exe = env::var_os("WINDIR").map_or_else(|| "explorer.exe".into(), |d| Path::new(&d).join("explorer.exe"));
    if let Err(e) = Command::new(exe).raw_arg(arg).spawn() {
        crate::journal::say!("Cannot start Explorer: {e}");
    }
}

pub fn open(target: &str) {
    explorer(format!("\"{target}\""));
}

pub fn show_in_folder(file: &Path) {
    explorer(format!("/select,\"{}\"", file.display()));
}

// MARK: - Theme

/// Whether the taskbar is light; it can differ from the theme of the apps.
pub fn light_taskbar() -> bool {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: Handle,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut u32,
            size: *mut u32,
        ) -> i32;
    }
    const CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const DWORD_ONLY: u32 = 0x10;
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = wide("SystemUsesLightTheme");
    let (mut data, mut size) = (0u32, 4u32);
    let status = unsafe {
        RegGetValueW(
            CURRENT_USER as Handle,
            key.as_ptr(),
            value.as_ptr(),
            DWORD_ONLY,
            std::ptr::null_mut(),
            &mut data,
            &mut size,
        )
    };
    status == 0 && data == 1
}

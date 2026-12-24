//! Ctrl-C and SIGTERM during an upgrade, with the outcomes of the Go build: the program being run
//! is stopped, and until the new binary is installed the upgrade is cancelled (its files removed,
//! "cancelled", exit 2). After that the upgrade is done and only `skill sync` is cut short.
//!
//! On Windows the default applies: the process ends at once.

#[cfg(unix)]
pub use unix::*;

#[cfg(unix)]
mod unix {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering::SeqCst};

    // The standard library links the C library but does not expose signals.
    unsafe extern "C" {
        fn signal(signum: c_int, handler: usize) -> usize;
        fn kill(pid: c_int, signum: c_int) -> c_int;
        fn unlink(path: *const c_char) -> c_int;
        fn write(fd: c_int, buf: *const c_void, len: usize) -> isize;
        fn _exit(code: c_int) -> !;
    }

    const SIGINT: c_int = 2;
    const SIGKILL: c_int = 9;
    const SIGTERM: c_int = 15;
    const DEFAULT: usize = 0;

    /// The lock and the candidate binary.
    static PATHS: [AtomicPtr<c_char>; 2] = [const { AtomicPtr::new(null_mut()) }; 2];
    /// The process being waited for, 0 without one.
    static CHILD: AtomicI32 = AtomicI32::new(0);
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static CANCELLED: AtomicBool = AtomicBool::new(false);

    /// Calls only async-signal-safe functions.
    extern "C" fn cancel(_: c_int) {
        const TEXT: &[u8] = b"cancelled\n";
        let child = CHILD.load(SeqCst);
        // SAFETY: CHILD is a child that was not waited for yet, so its number is not reused; a
        // stored pointer is a C string that is never freed.
        unsafe {
            if child > 0 {
                kill(child, SIGKILL);
            }
            if INSTALLED.load(SeqCst) {
                CANCELLED.store(true, SeqCst);
                // A second signal ends the process, as in Go.
                signal(SIGINT, DEFAULT);
                signal(SIGTERM, DEFAULT);
                return;
            }
            for path in &PATHS {
                let path = path.load(SeqCst);
                if !path.is_null() {
                    unlink(path);
                }
            }
            write(2, TEXT.as_ptr().cast(), TEXT.len());
            _exit(2)
        }
    }

    /// Handles signals from here to the end of the process.
    pub fn watch() {
        let handler = cancel as extern "C" fn(c_int) as usize;
        // SAFETY: the handler has the signature that signal() wants.
        unsafe {
            signal(SIGINT, handler);
            signal(SIGTERM, handler);
        }
    }

    /// Call right before the new binary takes the old one's place: from then on a signal must not
    /// report a cancelled upgrade.
    pub fn installing() {
        INSTALLED.store(true, SeqCst);
    }

    /// Whether a signal arrived after `installing`.
    pub fn cancelled() -> bool {
        CANCELLED.load(SeqCst)
    }

    /// Kills process `id` when a signal arrives, until the guard is dropped.
    pub struct Running;

    pub fn running(id: u32) -> Running {
        CHILD.store(id.try_into().unwrap_or(0), SeqCst);
        if cancelled() {
            // The signal came while the process was starting.
            // SAFETY: the caller has just started it and not waited for it.
            unsafe { kill(CHILD.load(SeqCst), SIGKILL) };
        }
        Running
    }

    impl Drop for Running {
        fn drop(&mut self) {
            CHILD.store(0, SeqCst);
        }
    }

    pub struct Guard(Option<usize>);

    /// Removes the file at `path` when a signal cancels the upgrade before the guard is dropped.
    pub fn remove_on_signal(path: &Path) -> Guard {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return Guard(None);
        };
        // Leaked, so the handler can read it at any time: two short strings per run.
        let path = path.into_raw();
        let free = |slot: &AtomicPtr<c_char>| {
            slot.compare_exchange(null_mut(), path, SeqCst, SeqCst)
                .is_ok()
        };
        Guard(PATHS.iter().position(free))
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(i) = self.0 {
                PATHS[i].store(null_mut(), SeqCst);
            }
        }
    }
}

#[cfg(not(unix))]
pub use other::*;

#[cfg(not(unix))]
mod other {
    pub struct Guard;
    pub struct Running;

    pub fn watch() {}
    pub fn installing() {}
    pub fn cancelled() -> bool {
        false
    }
    pub fn running(_: u32) -> Running {
        Running
    }
    pub fn remove_on_signal(_: &std::path::Path) -> Guard {
        Guard
    }
}

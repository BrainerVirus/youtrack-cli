//! Ctrl-C and SIGTERM during an upgrade: remove the lock and the unfinished binary, print
//! "cancelled" and exit 2, as the Go build does. Without this, a cancelled upgrade would keep the
//! next one out until the lock is stale.

use std::path::Path;

#[cfg(unix)]
mod unix {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicPtr, Ordering};

    // The standard library links the C library but does not expose signals.
    unsafe extern "C" {
        fn signal(signum: c_int, handler: extern "C" fn(c_int)) -> usize;
        fn unlink(path: *const c_char) -> c_int;
        fn write(fd: c_int, buf: *const c_void, len: usize) -> isize;
        fn _exit(code: c_int) -> !;
    }

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;

    /// The lock and the candidate binary.
    static PATHS: [AtomicPtr<c_char>; 2] = [const { AtomicPtr::new(null_mut()) }; 2];

    /// Calls only async-signal-safe functions.
    extern "C" fn cancel(_: c_int) {
        const TEXT: &[u8] = b"cancelled\n";
        // SAFETY: a stored pointer is a C string that is never freed.
        unsafe {
            for path in &PATHS {
                let path = path.load(Ordering::SeqCst);
                if !path.is_null() {
                    unlink(path);
                }
            }
            write(2, TEXT.as_ptr().cast(), TEXT.len());
            _exit(2)
        }
    }

    pub struct Guard(Option<usize>);

    pub fn remove_on_signal(path: &Path) -> Guard {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return Guard(None);
        };
        // Leaked, so the handler can read it at any time: two short strings per run.
        let path = path.into_raw();
        for (i, slot) in PATHS.iter().enumerate() {
            let set = slot.compare_exchange(null_mut(), path, Ordering::SeqCst, Ordering::SeqCst);
            if set.is_ok() {
                // SAFETY: the handler has the signature that signal() wants.
                unsafe {
                    signal(SIGINT, cancel);
                    signal(SIGTERM, cancel);
                }
                return Guard(Some(i));
            }
        }
        Guard(None)
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(i) = self.0 {
                PATHS[i].store(null_mut(), Ordering::SeqCst);
            }
        }
    }
}

#[cfg(unix)]
pub use unix::Guard;

#[cfg(not(unix))]
pub struct Guard;

/// Removes the file at `path` if a signal ends the process before the guard is dropped.
pub fn remove_on_signal(path: &Path) -> Guard {
    #[cfg(unix)]
    return unix::remove_on_signal(path);
    #[cfg(not(unix))]
    {
        let _ = path;
        Guard
    }
}

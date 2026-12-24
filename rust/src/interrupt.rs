//! Ctrl-C and SIGTERM: "cancelled" and exit 2 for every command, as in the Go build. Questions and
//! upgrades have more to undo and handle the signals themselves while they run.

pub use system::{Guard, on_cancel, watch};

#[cfg(unix)]
mod system {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicPtr, Ordering::SeqCst};

    // The standard library links the C library but does not expose signals.
    unsafe extern "C" {
        fn signal(signum: c_int, handler: usize) -> usize;
        fn strlen(s: *const c_char) -> usize;
        fn unlink(path: *const c_char) -> c_int;
        fn write(fd: c_int, buf: *const c_void, len: usize) -> isize;
        fn _exit(code: c_int) -> !;
    }

    const SIGNALS: [c_int; 2] = [2, 15]; // SIGINT, SIGTERM

    static REMOVE: AtomicPtr<c_char> = AtomicPtr::new(null_mut());
    static SAY: AtomicPtr<c_char> = AtomicPtr::new(null_mut());

    /// Calls only async-signal-safe functions.
    extern "C" fn cancel(_: c_int) {
        // SAFETY: a stored pointer is a C string that is never freed.
        unsafe {
            let (path, text) = (REMOVE.load(SeqCst), SAY.load(SeqCst));
            if !path.is_null() {
                unlink(path);
            }
            for text in [text.cast_const(), c"cancelled\n".as_ptr()] {
                if !text.is_null() {
                    write(2, text.cast(), strlen(text));
                }
            }
            _exit(2)
        }
    }

    /// From here on, a signal cancels the command.
    pub fn watch() {
        let handler = cancel as extern "C" fn(c_int) as usize;
        for s in SIGNALS {
            // SAFETY: the handler has the signature that signal() wants.
            unsafe { signal(s, handler) };
        }
    }

    pub struct Guard;

    /// Until the guard is dropped, a signal also removes the file at `path` and prints `say`. There
    /// is one guard at a time.
    pub fn on_cancel(path: Option<&Path>, say: &str) -> Guard {
        // Leaked, so the handler can read them at any time: two short strings per file.
        let raw = |b: &[u8]| CString::new(b).map_or(null_mut(), CString::into_raw);
        SAY.store(raw(say.as_bytes()), SeqCst);
        REMOVE.store(
            path.map_or(null_mut(), |p| raw(p.as_os_str().as_bytes())),
            SeqCst,
        );
        Guard
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            REMOVE.store(null_mut(), SeqCst);
            SAY.store(null_mut(), SeqCst);
        }
    }
}

/// Windows has no SIGTERM, and runs the handler on a thread of its own.
#[cfg(windows)]
mod system {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
    };
    use windows_sys::core::BOOL;

    static UNDO: Mutex<(Option<PathBuf>, String)> = Mutex::new((None, String::new()));

    unsafe extern "system" fn cancel(event: u32) -> BOOL {
        if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
            return 0;
        }
        // Held to the end, so the command cannot go on to another file meanwhile.
        let undo = UNDO.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(path) = &undo.0 {
            let _ = std::fs::remove_file(path);
        }
        eprintln!("{}cancelled", undo.1);
        std::process::exit(2);
    }

    /// From here on, Ctrl-C and Ctrl-Break cancel the command.
    pub fn watch() {
        // SAFETY: the handler has the signature Windows wants and lives as long as the program.
        unsafe { SetConsoleCtrlHandler(Some(cancel), 1) };
    }

    pub struct Guard;

    /// Until the guard is dropped, a cancelled command also removes the file at `path` and prints
    /// `say`. There is one guard at a time.
    pub fn on_cancel(path: Option<&Path>, say: &str) -> Guard {
        *UNDO.lock().unwrap_or_else(PoisonError::into_inner) =
            (path.map(PathBuf::from), say.into());
        Guard
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            *UNDO.lock().unwrap_or_else(PoisonError::into_inner) = (None, String::new());
        }
    }
}

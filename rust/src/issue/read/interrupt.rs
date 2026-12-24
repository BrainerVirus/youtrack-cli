//! Ctrl-C and SIGTERM while files are downloaded: the partial file must go before the process ends.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

static STOP: AtomicBool = AtomicBool::new(false);

/// From here on, a signal does not end the process. `stopped` runs instead, on a thread of its own,
/// and again until it ends the process or the program is done.
pub fn watch(stopped: impl Fn() + Send + 'static) {
    listen();
    std::thread::spawn(move || {
        loop {
            // A handler may do next to nothing, so it only sets a flag.
            std::thread::sleep(Duration::from_millis(50));
            if STOP.load(SeqCst) {
                stopped();
            }
        }
    });
}

#[cfg(unix)]
fn listen() {
    use std::ffi::c_int;

    // The standard library links the C library but has no signals.
    unsafe extern "C" {
        fn signal(signum: c_int, handler: usize) -> usize;
    }
    const DEFAULT: usize = 0;
    const SIGNALS: [c_int; 2] = [2, 15]; // SIGINT, SIGTERM

    extern "C" fn stop(_: c_int) {
        STOP.store(true, SeqCst);
        for s in SIGNALS {
            // A second one ends the process, as in Go.
            // SAFETY: signal() may be called in a handler.
            unsafe { signal(s, DEFAULT) };
        }
    }
    let handler = stop as extern "C" fn(c_int) as usize;
    for s in SIGNALS {
        // SAFETY: the handler has the type signal() wants and only calls what a handler may.
        unsafe { signal(s, handler) };
    }
}

#[cfg(windows)]
fn listen() {
    // The standard library links kernel32 but has no console events.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: extern "system" fn(u32) -> i32, add: i32) -> i32;
    }
    extern "system" fn stop(event: u32) -> i32 {
        // Ctrl-C and Ctrl-Break; closing the window ends the process.
        i32::from(event < 2 && !STOP.swap(true, SeqCst))
    }
    // SAFETY: the handler has the type the function wants and lives as long as the process.
    unsafe { SetConsoleCtrlHandler(stop, 1) };
}

#[cfg(not(any(unix, windows)))]
fn listen() {}

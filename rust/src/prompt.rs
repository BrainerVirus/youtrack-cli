//! Questions on the terminal. They go to stderr, so stdout stays clean for data.

use std::io::{BufRead, ErrorKind, IsTerminal, Write};

use crate::fault::{Fault, Result};

/// End of input (Ctrl-D) at a question: the user cancelled, which is exit code 2.
pub struct Cancelled;

/// An answer, or the end of the input.
pub type Answer<T> = Result<std::result::Result<T, Cancelled>>;

/// Asks on `out` and reads the answers from `input`.
pub struct Prompter<R, W> {
    pub input: R,
    pub out: W,
    /// Held while the questions are asked; None when they are not on a terminal.
    signals: Option<signals::Watch>,
}

impl<R: BufRead, W: Write> Prompter<R, W> {
    fn say(&mut self, text: &str) {
        // A terminal that cannot show the question cannot show an error either.
        let _ = self.out.write_all(text.as_bytes());
        let _ = self.out.flush();
    }

    fn line(&mut self) -> Answer<String> {
        let mut line = String::new();
        match self.input.read_line(&mut line) {
            Ok(0) => Ok(Err(Cancelled)),
            Ok(_) => Ok(Ok(line.trim().into())),
            Err(e) => Err(Fault::Other(e.to_string())),
        }
    }

    /// An empty answer means `default`.
    pub fn input(&mut self, question: &str, default: &str) -> Answer<String> {
        if default.is_empty() {
            self.say(&format!("? {question} "));
        } else {
            self.say(&format!("? {question} ({default}) "));
        }
        Ok(self.line()?.map(|answer| {
            if answer.is_empty() {
                default.into()
            } else {
                answer
            }
        }))
    }

    /// A yes or no, where an empty answer is no.
    pub fn confirm(&mut self, question: &str) -> Answer<bool> {
        loop {
            let answer = match self.input(&format!("{question} (y/N)"), "")? {
                Ok(a) => a.to_lowercase(),
                Err(Cancelled) => return Ok(Err(Cancelled)),
            };
            match answer.as_str() {
                "y" | "yes" => return Ok(Ok(true)),
                "" | "n" | "no" => return Ok(Ok(false)),
                _ => self.say("Answer y or n.\n"),
            }
        }
    }

    /// The index of the chosen option.
    pub fn select(&mut self, question: &str, options: &[String], default: usize) -> Answer<usize> {
        self.say(&format!("? {question}\n"));
        for (i, option) in options.iter().enumerate() {
            self.say(&format!("  {}) {option}\n", i + 1));
        }
        loop {
            let answer = match self.input("Choose a number:", &(default + 1).to_string())? {
                Ok(a) => a,
                Err(Cancelled) => return Ok(Err(Cancelled)),
            };
            match answer.parse::<usize>() {
                Ok(n) if (1..=options.len()).contains(&n) => return Ok(Ok(n - 1)),
                _ => self.say(&format!(
                    "Enter a number between 1 and {}.\n",
                    options.len()
                )),
            }
        }
    }

    /// Reads a line without showing it when standard input is a terminal.
    pub fn password(&mut self, question: &str) -> Answer<String> {
        self.say(&format!("? {question} "));
        if !std::io::stdin().is_terminal() {
            return self.line();
        }
        let hidden = self.signals.as_ref().map(signals::Watch::hide);
        let config = rpassword::ConfigBuilder::new().output_discard().build();
        let read = rpassword::read_password_with_config(config);
        drop(hidden);
        self.say("\n");
        match read {
            Ok(secret) => Ok(Ok(secret.trim().into())),
            Err(e) if matches!(e.kind(), ErrorKind::UnexpectedEof | ErrorKind::Interrupted) => {
                Ok(Err(Cancelled))
            }
            Err(e) => Err(Fault::Other(e.to_string())),
        }
    }
}

/// Asks on the process's own terminal.
pub fn terminal() -> Prompter<impl BufRead, impl Write> {
    Prompter {
        input: std::io::stdin().lock(),
        out: std::io::stderr(),
        signals: Some(signals::watch()),
    }
}

/// Ctrl-C and SIGTERM at a question: "cancelled" and exit 2, with the echo back on. Only while a
/// question is asked, so it stays out of the way of a command's own handling.
#[cfg(unix)]
mod signals {
    use std::cell::UnsafeCell;
    use std::ffi::{c_int, c_void};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    // The standard library links the C library but does not expose signals or terminals.
    unsafe extern "C" {
        fn signal(signum: c_int, handler: usize) -> usize;
        fn write(fd: c_int, buf: *const c_void, len: usize) -> isize;
        fn tcgetattr(fd: c_int, state: *mut c_void) -> c_int;
        fn tcsetattr(fd: c_int, when: c_int, state: *const c_void) -> c_int;
        fn _exit(code: c_int) -> !;
    }

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    const NOW: c_int = 0;

    /// Room for a struct termios, which is 60 bytes on Linux and 72 on macOS.
    #[repr(align(8))]
    struct State(UnsafeCell<[u8; 256]>);

    // SAFETY: written only before HIDDEN is set, and read only after.
    unsafe impl Sync for State {}

    /// The terminal as it was before a hidden question.
    static STATE: State = State(UnsafeCell::new([0; 256]));
    static HIDDEN: AtomicBool = AtomicBool::new(false);

    /// Calls only async-signal-safe functions.
    extern "C" fn cancel(_: c_int) {
        // The cursor is still behind a hidden question: its Enter was never typed.
        let mut text: &[u8] = b"cancelled\n";
        // SAFETY: STATE was filled by tcgetattr when HIDDEN is set.
        unsafe {
            if HIDDEN.load(SeqCst) {
                tcsetattr(0, NOW, STATE.0.get().cast());
                text = b"\ncancelled\n";
            }
            crate::interrupt::say();
            write(2, text.as_ptr().cast(), text.len());
            _exit(2)
        }
    }

    /// What handled the two signals before.
    pub struct Watch([usize; 2]);

    pub fn watch() -> Watch {
        let handler = cancel as extern "C" fn(c_int) as usize;
        // SAFETY: the handler has the signature that signal() wants.
        Watch([SIGINT, SIGTERM].map(|s| unsafe { signal(s, handler) }))
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            // SAFETY: these are the handlers signal() returned.
            unsafe {
                signal(SIGINT, self.0[0]);
                signal(SIGTERM, self.0[1]);
            }
        }
    }

    pub struct Hidden;

    impl Watch {
        /// Until the guard is dropped, a signal puts the terminal back as it is now.
        pub fn hide(&self) -> Hidden {
            // SAFETY: STATE has room for the struct and HIDDEN is not set, so nobody reads it.
            if unsafe { tcgetattr(0, STATE.0.get().cast()) } == 0 {
                HIDDEN.store(true, SeqCst);
            }
            Hidden
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            HIDDEN.store(false, SeqCst);
        }
    }
}

/// Ctrl-C at a question: "cancelled" and exit 2. Windows has no SIGTERM.
#[cfg(windows)]
mod signals {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
    };
    use windows_sys::core::BOOL;

    static HIDDEN: AtomicBool = AtomicBool::new(false);

    /// Runs on a thread of its own.
    unsafe extern "system" fn cancel(event: u32) -> BOOL {
        if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
            return 0;
        }
        // At a hidden question rpassword sends the event itself, after it has put the console back,
        // and then says it was interrupted.
        if !HIDDEN.load(SeqCst) || event == CTRL_BREAK_EVENT {
            crate::interrupt::say();
            eprintln!("cancelled");
            std::process::exit(2);
        }
        1
    }

    pub struct Watch;

    pub fn watch() -> Watch {
        // SAFETY: the handler has the signature Windows wants and lives as long as the program.
        unsafe { SetConsoleCtrlHandler(Some(cancel), 1) };
        Watch
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            // SAFETY: removes the handler that `watch` added.
            unsafe { SetConsoleCtrlHandler(Some(cancel), 0) };
        }
    }

    pub struct Hidden;

    impl Watch {
        pub fn hide(&self) -> Hidden {
            HIDDEN.store(true, SeqCst);
            Hidden
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            HIDDEN.store(false, SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(input: &str) -> Prompter<&[u8], Vec<u8>> {
        Prompter {
            input: input.as_bytes(),
            out: vec![],
            signals: None,
        }
    }

    #[test]
    fn given_an_answer_it_is_trimmed_and_an_empty_one_is_the_default() {
        let mut p = with(" acme \r\n\n");
        assert!(matches!(p.input("Host:", ""), Ok(Ok(a)) if a == "acme"));
        assert!(matches!(p.input("Host:", "dflt"), Ok(Ok(a)) if a == "dflt"));
        assert!(matches!(p.input("Host:", "dflt"), Ok(Err(Cancelled))));
        assert_eq!(p.out, b"? Host: ? Host: (dflt) ? Host: (dflt) ");
    }

    #[test]
    fn given_a_list_it_asks_until_the_number_is_on_it() {
        let options = ["a".to_string(), "b".to_string()];
        let mut p = with("x\n3\n1\n");
        assert!(matches!(p.select("Default host:", &options, 1), Ok(Ok(0))));
        let again = "? Choose a number: (2) Enter a number between 1 and 2.\n";
        assert_eq!(
            String::from_utf8(p.out).unwrap(),
            format!("? Default host:\n  1) a\n  2) b\n{again}{again}? Choose a number: (2) ")
        );
        assert!(matches!(with("\n").select("", &options, 1), Ok(Ok(1))));
        assert!(matches!(
            with("").select("", &options, 1),
            Ok(Err(Cancelled))
        ));
    }
}

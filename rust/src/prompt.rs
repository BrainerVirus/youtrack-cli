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
        let config = rpassword::ConfigBuilder::new().output_discard().build();
        let read = rpassword::read_password_with_config(config);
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(input: &str) -> Prompter<&[u8], Vec<u8>> {
        Prompter {
            input: input.as_bytes(),
            out: vec![],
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

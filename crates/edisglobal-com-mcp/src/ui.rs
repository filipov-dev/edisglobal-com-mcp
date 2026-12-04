//! Взаимодействие с пользователем в интерактивных командах (`auth login`, `connect`, `ui`).
//!
//! Вынесено в трейт, чтобы сценарии можно было тестировать без терминала: тесты
//! подставляют [`testing::ScriptedUi`] с заранее заданными ответами.

use std::io::{self, BufRead, Write};

/// Взаимодействие с пользователем.
pub trait Ui {
    /// Выводит строку пользователю.
    fn say(&mut self, line: &str);
    /// Скрытый ввод пароля: значение не отображается в терминале.
    fn read_password(&mut self, prompt: &str) -> io::Result<String>;
    /// Обычный (видимый) ввод строки, например email.
    fn ask(&mut self, prompt: &str) -> io::Result<String>;
    /// Вопрос «да/нет»; пустой ответ — `default`. EOF на stdin считается отказом.
    fn confirm(&mut self, question: &str, default: bool) -> io::Result<bool>;
}

/// Разбирает ответ на вопрос «да/нет». `None` — ответ не распознан.
pub fn parse_yes_no(answer: &str, default: bool) -> Option<bool> {
    match answer.trim().to_ascii_lowercase().as_str() {
        "" => Some(default),
        "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

/// Терминал: вывод в stdout, пароль через `rpassword` (читает напрямую из TTY без эха).
#[derive(Debug, Default)]
pub struct TerminalUi;

impl Ui for TerminalUi {
    fn say(&mut self, line: &str) {
        println!("{line}");
    }

    fn read_password(&mut self, prompt: &str) -> io::Result<String> {
        rpassword::prompt_password(prompt)
    }

    fn ask(&mut self, prompt: &str) -> io::Result<String> {
        print!("{prompt}");
        io::stdout().flush()?;
        let mut answer = String::new();
        if io::stdin().lock().read_line(&mut answer)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "no answer on stdin",
            ));
        }
        Ok(answer.trim().to_owned())
    }

    fn confirm(&mut self, question: &str, default: bool) -> io::Result<bool> {
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        loop {
            print!("{question} {hint} ");
            io::stdout().flush()?;
            let mut answer = String::new();
            // EOF (например, stdin не терминал) считается отказом, а не ответом по умолчанию.
            if io::stdin().lock().read_line(&mut answer)? == 0 {
                println!();
                return Ok(false);
            }
            match parse_yes_no(&answer, default) {
                Some(value) => return Ok(value),
                None => println!("Please answer y or n."),
            }
        }
    }
}

/// Вывод в память без вопросов и ввода: для действий из TUI (`ui`), где терминал занят
/// интерфейсом. Ввод — ошибка, «да/нет» — отказ.
#[derive(Debug, Default)]
pub struct CaptureUi {
    pub lines: Vec<String>,
}

impl Ui for CaptureUi {
    fn say(&mut self, line: &str) {
        self.lines.push(line.to_owned());
    }

    fn read_password(&mut self, _prompt: &str) -> io::Result<String> {
        Err(io::Error::other("password input is not available here"))
    }

    fn ask(&mut self, _prompt: &str) -> io::Result<String> {
        Err(io::Error::other("input is not available here"))
    }

    fn confirm(&mut self, _question: &str, _default: bool) -> io::Result<bool> {
        Ok(false)
    }
}

#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;

    use super::*;

    /// Сценарий ввода для тестов: заранее заданные пароли, строки и ответы «да/нет»; весь
    /// вывод и все вопросы сохраняются. Настоящий терминал не открывается.
    #[derive(Debug, Default)]
    pub struct ScriptedUi {
        /// Пароли для скрытого ввода, по порядку.
        pub passwords: VecDeque<String>,
        /// Ответы на видимые вопросы, по порядку.
        pub inputs: VecDeque<String>,
        /// Ответы «да/нет», по порядку.
        pub answers: VecDeque<bool>,
        /// Всё, что сценарий вывел пользователю.
        pub output: Vec<String>,
        /// Заданные вопросы «да/нет».
        pub questions: Vec<String>,
        /// Подсказки ввода (видимого и скрытого).
        pub prompts: Vec<String>,
    }

    impl ScriptedUi {
        /// Весь вывод одной строкой.
        pub fn text(&self) -> String {
            self.output.join("\n")
        }
    }

    impl Ui for ScriptedUi {
        fn say(&mut self, line: &str) {
            self.output.push(line.to_owned());
        }

        fn read_password(&mut self, prompt: &str) -> io::Result<String> {
            self.prompts.push(prompt.to_owned());
            self.passwords
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no password scripted"))
        }

        fn ask(&mut self, prompt: &str) -> io::Result<String> {
            self.prompts.push(prompt.to_owned());
            self.inputs
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no input scripted"))
        }

        fn confirm(&mut self, question: &str, _default: bool) -> io::Result<bool> {
            self.questions.push(question.to_owned());
            self.answers
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "no answer scripted"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yes_no_answers() {
        assert_eq!(parse_yes_no("", true), Some(true));
        assert_eq!(parse_yes_no(" ", false), Some(false));
        assert_eq!(parse_yes_no("Y", false), Some(true));
        assert_eq!(parse_yes_no("yes", false), Some(true));
        assert_eq!(parse_yes_no("No", true), Some(false));
        assert_eq!(parse_yes_no("maybe", true), None);
    }

    #[test]
    fn capture_ui_refuses_input() {
        let mut ui = CaptureUi::default();
        ui.say("hello");
        assert!(ui.read_password("Password: ").is_err());
        assert!(ui.ask("Email: ").is_err());
        assert!(!ui.confirm("Sure?", true).unwrap());
        assert_eq!(ui.lines, ["hello"]);
    }
}

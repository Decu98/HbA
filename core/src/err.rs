//! Minimal error handling (replaces `anyhow`): an error is a chain of messages, outermost first.
//! `{e}` shows the outermost message, `{e:#}` the whole chain joined with ": ".

use std::fmt::{self, Display};

pub struct Error {
    messages: Vec<String>,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn msg(message: impl Display) -> Self {
        Error {
            messages: vec![message.to_string()],
        }
    }

    /// Wraps the error in an outer message.
    pub fn context(mut self, context: impl Display) -> Self {
        self.messages.insert(0, context.to_string());
        self
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            f.write_str(&self.messages.join(": "))
        } else {
            f.write_str(self.messages.first().map_or("", String::as_str))
        }
    }
}

/// Debug shows the full chain, so `main` returning an error prints everything useful.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:#}")
    }
}

// `Error` itself deliberately does not implement std::error::Error, which keeps this blanket
// conversion coherent (the same design as anyhow).
impl<E: std::error::Error + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        let mut messages = vec![e.to_string()];
        let mut source = e.source();
        while let Some(s) = source {
            messages.push(s.to_string());
            source = s.source();
        }
        Error { messages }
    }
}

/// `.context(..)` / `.with_context(|| ..)` on results and options.
pub trait Context<T> {
    fn context<C: Display>(self, context: C) -> Result<T>;
    fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T>;
}

impl<T, E: Into<Error>> Context<T> for std::result::Result<T, E> {
    fn context<C: Display>(self, context: C) -> Result<T> {
        self.map_err(|e| e.into().context(context))
    }
    fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.map_err(|e| e.into().context(f()))
    }
}

impl<T> Context<T> for Option<T> {
    fn context<C: Display>(self, context: C) -> Result<T> {
        self.ok_or_else(|| Error::msg(context))
    }
    fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.ok_or_else(|| Error::msg(f()))
    }
}

/// Builds an [`Error`] from a format string or any `Display` value.
#[macro_export]
macro_rules! error {
    ($msg:literal $(,)?) => { $crate::err::Error::msg(format!($msg)) };
    ($fmt:literal, $($arg:tt)+) => { $crate::err::Error::msg(format!($fmt, $($arg)+)) };
    ($err:expr $(,)?) => { $crate::err::Error::msg($err) };
}

/// Returns early with an error.
#[macro_export]
macro_rules! bail {
    ($($t:tt)+) => { return Err($crate::error!($($t)+)) };
}

/// Returns early with an error unless the condition holds.
#[macro_export]
macro_rules! ensure {
    ($cond:expr, $($t:tt)+) => {
        if !$cond {
            $crate::bail!($($t)+);
        }
    };
}

pub use crate::{bail, ensure, error};

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<i32> {
        let n: i32 = s
            .parse()
            .with_context(|| format!("'{s}' is not a number"))?;
        ensure!(n >= 0, "{n} is negative");
        if n > 100 {
            bail!("too big");
        }
        Ok(n)
    }

    #[test]
    fn messages_and_chain() {
        assert_eq!(parse("7").unwrap(), 7);
        let e = parse("x").unwrap_err();
        assert_eq!(e.to_string(), "'x' is not a number");
        assert_eq!(
            format!("{e:#}"),
            "'x' is not a number: invalid digit found in string"
        );
        assert_eq!(parse("-3").unwrap_err().to_string(), "-3 is negative");
        assert_eq!(parse("500").unwrap_err().to_string(), "too big");
        let wrapped = parse("x").unwrap_err().context("loading settings");
        assert_eq!(
            format!("{wrapped:#}"),
            "loading settings: 'x' is not a number: invalid digit found in string"
        );
        assert_eq!(format!("{wrapped:?}"), format!("{wrapped:#}"));
        let none: Option<u8> = None;
        assert_eq!(none.context("missing").unwrap_err().to_string(), "missing");
        let dynamic = String::from("from a String");
        assert_eq!(error!(dynamic).to_string(), "from a String");
        let n = 3;
        assert_eq!(error!("n = {n}").to_string(), "n = 3");
        assert_eq!(error!("{} + {}", 1, 2).to_string(), "1 + 2");
    }
}

//! Errors written for the caller, usually an agent: what went wrong, where, and what to
//! write instead.

use std::fmt;

use crate::sqlstate::SqlState;

/// Where a diagnostic points, 1-based like `sqlparser`'s locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    pub line: u64,
    pub column: u64,
}

impl Location {
    /// `sqlparser` uses line 0 for "unknown".
    pub(crate) fn known(at: sqlparser::tokenizer::Location) -> Option<Self> {
        (at.line > 0).then_some(Self {
            line: at.line,
            column: at.column,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: SqlState,
    pub message: String,
    pub at: Option<Location>,
    pub hint: Option<String>,
}

pub type Result<T, E = Diagnostic> = std::result::Result<T, E>;

impl Diagnostic {
    pub fn new(message: impl Into<String>, at: Option<Location>) -> Self {
        Self {
            code: SqlState::REFUSED,
            message: message.into(),
            at,
            hint: None,
        }
    }

    #[must_use]
    pub fn code(mut self, code: SqlState) -> Self {
        self.code = code;
        self
    }

    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Adds "did you mean" when one of `known` is close to `wrote`.
    #[must_use]
    pub fn did_you_mean<'a>(
        self,
        wrote: &str,
        known: impl IntoIterator<Item = &'a str>,
        print: impl Fn(&str) -> String,
    ) -> Self {
        let wrote = wrote.to_lowercase();
        let closest = known
            .into_iter()
            .map(|name| {
                (
                    strsim::damerau_levenshtein(&wrote, &name.to_lowercase()),
                    name,
                )
            })
            .filter(|(distance, name)| *distance <= name.len().div_ceil(4))
            .min();
        match closest {
            Some((_, name)) => self.hint(format!("did you mean `{}`?", print(name))),
            None => self,
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(at) = self.at {
            write!(f, "{}:{}: ", at.line, at.column)?;
        }
        f.write_str(&self.message)?;
        match &self.hint {
            Some(hint) => write!(f, "\nhint: {hint}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for Diagnostic {}

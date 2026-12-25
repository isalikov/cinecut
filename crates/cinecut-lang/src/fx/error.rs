//! Places in definitions and drawings, and the one error type of effects.

use super::Files;
use crate::ast::Span;
use crate::error::LangError;
use std::fmt;

/// A place in a definition, or in one of its drawing files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// The drawing file, by the path the definition gives; `None`: the definition itself.
    pub file: Option<String>,
    pub span: Span,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.file {
            Some(file) => write!(f, "{file} line {}", self.span),
            None => write!(f, "line {}", self.span),
        }
    }
}

/// What is wrong with a definition, its arguments or one of its frames, and where.
#[derive(Debug, Clone, PartialEq)]
pub struct FxError {
    pub place: Place,
    pub message: String,
    /// The argument of the call the error is about: the caller knows better where that stands.
    pub arg: Option<String>,
}

impl FxError {
    pub fn new(place: Place, message: impl Into<String>) -> FxError {
        FxError {
            place,
            message: message.into(),
            arg: None,
        }
    }

    /// An error of the language in the definition, or in the drawing `file`.
    pub(super) fn of(file: Option<&str>, e: LangError) -> FxError {
        FxError::new(
            Place {
                file: file.map(String::from),
                span: e.span,
            },
            e.message,
        )
    }

    /// The error with the line it points at and a caret, like the errors of scripts. `source` is
    /// the text that was compiled; the texts of drawing files come from `files`.
    pub fn render(&self, source: &str, files: &Files) -> String {
        let text = self
            .place
            .file
            .as_ref()
            .and_then(|f| files.drawings.get(f))
            .map_or(source, String::as_str);
        let shown = LangError::new(self.place.span, self.message.clone()).render(text);
        match &self.place.file {
            Some(f) => format!("{f} {shown}"),
            None => shown,
        }
    }
}

impl fmt::Display for FxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.place, self.message)
    }
}

impl std::error::Error for FxError {}

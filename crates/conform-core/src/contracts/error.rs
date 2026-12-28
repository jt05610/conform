//! Error and diagnostic types shared by every contract.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub location: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl Diagnostic {
    pub fn new(code: &str, location: impl Into<String>, message: impl Into<String>) -> Self {
        Diagnostic {
            code: code.into(),
            location: location.into(),
            message: message.into(),
            hint: None,
        }
    }
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}: {}", self.code, self.location, self.message)?;
        if let Some(h) = &self.hint {
            write!(f, " (hint: {h})")?;
        }
        Ok(())
    }
}

fn join(d: &[Diagnostic]) -> String {
    d.iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Debug, thiserror::Error)]
pub enum ContractError {
    #[error("cannot read {path}: {message}")]
    Io { path: String, message: String },
    #[error("invalid JSON in {path}: {message}")]
    Json { path: String, message: String },
    #[error("unsupported {what} version {found}; this build supports {supported}")]
    UnsupportedVersion {
        what: String,
        found: u64,
        supported: u32,
    },
    #[error("{}", join(.0))]
    Invalid(Vec<Diagnostic>),
}

impl ContractError {
    pub fn diagnostics(&self) -> &[Diagnostic] {
        match self {
            ContractError::Invalid(d) => d,
            _ => &[],
        }
    }
    pub(crate) fn from_diagnostics(d: Vec<Diagnostic>) -> Result<(), ContractError> {
        if d.is_empty() {
            Ok(())
        } else {
            Err(ContractError::Invalid(d))
        }
    }
}

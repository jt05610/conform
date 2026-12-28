//! Source spans and diagnostics.

use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Span {
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub start: usize,
    pub end: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub file: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Span {
    pub fn to(self, other: Span) -> Span {
        Span {
            line: self.line,
            col: self.col,
            end_line: other.end_line,
            end_col: other.end_col,
            start: self.start,
            end: other.end,
            file: self.file,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Related {
    pub message: String,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub span: Span,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Related>,
}

impl Diagnostic {
    pub fn new(
        severity: Severity,
        code: &'static str,
        span: Span,
        message: impl Into<String>,
    ) -> Self {
        Diagnostic {
            severity,
            code,
            message: message.into(),
            hint: None,
            span,
            related: vec![],
        }
    }
    pub fn error(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, code, span, message)
    }
    pub fn warning(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, code, span, message)
    }
    pub fn note(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Note, code, span, message)
    }
    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = Some(h.into());
        self
    }
    pub fn related(mut self, message: impl Into<String>, span: Span) -> Self {
        self.related.push(Related {
            message: message.into(),
            span,
        });
        self
    }

    pub fn render(&self, file: &str) -> String {
        self.render_by(&|_| file)
    }

    pub fn render_files(&self, files: &[String]) -> String {
        self.render_by(&|s| files.get(s.file as usize).map_or("?", String::as_str))
    }

    fn render_by<'a>(&self, file_of: &dyn Fn(&Span) -> &'a str) -> String {
        let mut s = format!(
            "{}:{}:{}: {}[{}]: {}",
            file_of(&self.span),
            self.span.line,
            self.span.col,
            self.severity.as_str(),
            self.code,
            self.message
        );
        for r in &self.related {
            s.push_str(&format!(
                "\n    {}:{}:{}: {}",
                file_of(&r.span),
                r.span.line,
                r.span.col,
                r.message
            ));
        }
        if let Some(h) = &self.hint {
            s.push_str(&format!("\n    help: {h}"));
        }
        s
    }
}

pub fn has_errors(d: &[Diagnostic]) -> bool {
    d.iter().any(|x| x.severity == Severity::Error)
}

/// The errors about a net that was read completely: no object, state or arc is missing from it. After any other error
/// something may be missing.
const NET_IS_WHOLE: [&str; 8] = [
    "attribute_uninitialized",
    "created_at_an_end",
    "leaves_terminal",
    "no_terminal_state",
    "rule_without_object",
    "unfilled_response",
    "unset_field",
    "unsigned_field",
];

pub(crate) fn net_is_whole(d: &[Diagnostic]) -> bool {
    d.iter()
        .all(|x| x.severity != Severity::Error || NET_IS_WHOLE.contains(&x.code))
}

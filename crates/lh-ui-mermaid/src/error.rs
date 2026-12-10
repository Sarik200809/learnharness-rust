//! Typed render errors: the oracle `MermaidError` card shape
//! (source + message + Retry, `components/md-blocks.tsx:176` and
//! `components/mermaid-error.tsx:13-49` per spike `spec/spikes/merman.md:19`)
//! filled from merman's structured diagnostics.
//!
//! parity:
//! - Deviation D96 (`spec/parity-deviations.md`): TS pele parse messages are
//!   replaced by merman `TerminalDiagnostic` messages with spans; the card
//!   shape (source + Retry) is unchanged.
//! - `spec/spikes/merman.md:74-76` — parse failures are structured
//!   `Parse(TerminalDiagnostic { … span … })`, `NoDiagram` covers
//!   unrecognized/empty sources, and no valid-corpus input panicked.

/// Byte span into the *prepared* source (post-strip/clamp/frontmatter —
/// see [`crate::prepare`]) when merman reports one. Offsets are not
/// meaningful against the caller's original fence body; the UI card shows
/// message + original source, and `prepared_source` is kept for debugging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagnosticSpan {
    pub start: usize,
    pub end: usize,
}

/// Coarse classification of a [`MermaidError`], for telemetry/tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MermaidErrorKind {
    /// No diagram header was detected (empty, comment-only, garbage).
    NoDiagram,
    /// Diagram/frontmatter/directive parse failure.
    Parse,
    /// The family has no usable route in this wrapper (DrawList compact
    /// admission failed and outlined-SVG failed too), or outlined output
    /// failed the anchor-free safety scan.
    Unsupported,
    /// An input/output resource budget was exceeded.
    ResourceLimit,
    /// Anything else (internal engine error, JSON payload failure).
    Internal,
}

/// One failed render, shaped for the oracle `MermaidError` + Retry card.
///
/// Manual `Display`/`Error` impls: `thiserror` would claim the `source`
/// field as the error-source slot.
#[derive(Debug, Clone, PartialEq)]
pub struct MermaidError {
    /// Exact caller source (the fence body as passed in) — the card shows
    /// it and Retry re-renders it. Never rewritten.
    pub source: String,
    /// The source actually fed to merman (stripped/clamped/frontmatter
    /// synthesized), kept so spans and debugging stay honest.
    pub prepared_source: String,
    /// Human-readable diagnostic. For parse failures this is merman's
    /// terminal-safe message verbatim (`TerminalDiagnostic::
    /// terminal_safe_message`); D96 records the string change.
    pub message: String,
    /// Merman diagnostic code (e.g. `merman.parse.diagram_parse`) when the
    /// failure carries one.
    pub code: Option<String>,
    /// Diagram type merman detected before failing, when known.
    pub diagram_type: Option<String>,
    /// Byte span into `prepared_source`, when merman reports one.
    pub span: Option<DiagnosticSpan>,
    pub kind: MermaidErrorKind,
}

impl std::fmt::Display for MermaidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MermaidError {}

impl MermaidError {
    pub fn new(
        source: String,
        prepared_source: String,
        message: String,
        kind: MermaidErrorKind,
    ) -> Self {
        Self {
            source,
            prepared_source,
            message,
            code: None,
            diagram_type: None,
            span: None,
            kind,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_the_message() {
        let e = MermaidError::new(
            "broken".into(),
            "broken".into(),
            "no Mermaid diagram detected".into(),
            MermaidErrorKind::NoDiagram,
        );
        assert_eq!(e.to_string(), "no Mermaid diagram detected");
        assert_eq!(e.kind, MermaidErrorKind::NoDiagram);
    }
}

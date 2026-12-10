//! Typed math render errors.
//!
//! parity: `learnharness/components/mermaid-render.ts:55` pins Temml
//! `throwOnError: true` — invalid TeX is an error the caller turns into the
//! literal fallback (spec 06 §2.10); `spec/spikes/math.md` §Security verdict
//! shows RaTeX itself returns errors (never panics) on adversarial input.

/// Why a formula did not render. Surfaced inside [`crate::LiteralMath`] so
/// the UI can log/show the reason while painting the literal source.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum MathError {
    /// RaTeX parser rejected the TeX (unknown command, unclosed group,
    /// macro-expansion budget, recursion limit, trust-blocked command such
    /// as `\includegraphics`).
    #[error("math parse error at {position}: {message}", position = position.map(|p| p.to_string()).unwrap_or_else(|| "unknown".to_string()))]
    Parse {
        /// RaTeX `ParseError.message`, verbatim.
        message: String,
        /// Byte offset into the source when RaTeX reports one.
        position: Option<usize>,
    },
    /// RaTeX layout validation failed (output-work budget exceeded, invalid
    /// dashed-separator geometry).
    #[error("math layout error: {message}")]
    Layout {
        /// `validate_layout` message, verbatim.
        message: String,
    },
    /// The laid-out box exceeds the size clamp (deviation D91): width or
    /// height+depth over [`crate::MAX_BOX_DIM_EM`], or a non-finite
    /// dimension. Checked post-layout on the `DisplayList`.
    #[error(
        "math oversize: width={width_em}em height={height_em}em depth={depth_em}em exceeds {limit_em}em cap"
    )]
    Oversize {
        width_em: f64,
        height_em: f64,
        depth_em: f64,
        limit_em: f64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_strings_are_stable() {
        let parse = MathError::Parse {
            message: "boom".into(),
            position: Some(3),
        };
        assert_eq!(parse.to_string(), "math parse error at 3: boom");
        let layout = MathError::Layout {
            message: "too much".into(),
        };
        assert_eq!(layout.to_string(), "math layout error: too much");
        let over = MathError::Oversize {
            width_em: 10000.0,
            height_em: 1.0,
            depth_em: 0.0,
            limit_em: 300.0,
        };
        assert!(over.to_string().contains("10000em"));
    }
}

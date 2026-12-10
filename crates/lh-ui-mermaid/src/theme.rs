//! House theme snapshot for one render: the oracle `--pele-*` tokens
//! (`learnharness/app/globals.css:104-114`) as plain hex strings, plus the
//! holder context the Markdown layer renders into.
//!
//! parity:
//! - `learnharness/app/globals.css:104-114` — token names mirrored field for
//!   field (`--pele-bg`, `--pele-fg`, `--pele-muted`, `--pele-line`,
//!   `--pele-surface`, `--pele-surface-alt`, `--pele-border`, `--pele-accent`,
//!   `--pele-font`, `--pele-font-mono`, `--pele-radius`). Empty string means
//!   "no token" and the key is omitted from the synthesized `themeVariables`,
//!   so a default snapshot reproduces merman's own classic defaults.
//! - `learnharness/components/mermaid-render.ts:38,43-48` — the chart font
//!   size is pinned at 16px (`MERMAID_FONT_SIZE`, `PELE_RENDER_OPTIONS`);
//!   [`RenderContext::default`] carries exactly that.
//! - `spec/spikes/merman.md` §Contract verdicts (dark/light re-tint):
//!   classic themes keep identical viewBoxes across `themeVariables`
//!   changes, so house tokens re-tint without a geometry jump.

/// The chart base font size (px), pinned by the oracle host.
///
/// parity: `learnharness/components/mermaid-render.ts:38` —
/// `export const MERMAID_FONT_SIZE = 16`, used in `PELE_RENDER_OPTIONS`
/// (`:45`) and as the holder-em divisor (`components/md-blocks.tsx:166,185`
/// per spike `spec/spikes/merman.md:20`).
pub const FONT_SIZE_PX: f64 = 16.0;

/// Snapshot of the `--pele-*` house tokens for one render pass.
///
/// Color fields are hex strings (`"#445566"`, `#rgb`, `#rrggbb`, with or
/// without `#` — merman parses both); empty means omit. Mapping into
/// merman classic `themeVariables` (documented wrapper choice, spike
/// duty 4 — the spike proved the key set `background`, `primaryColor`,
/// `primaryTextColor`, `lineColor`, `fontSize` at
/// `spec/spikes/merman.md:167-168`):
///
/// | field | themeVariables key |
/// |---|---|
/// | `bg` (`--pele-bg`) | `background` |
/// | `surface` (`--pele-surface`) | `primaryColor`, `mainBkg` |
///
/// `mainBkg` is load-bearing, not redundant: merman's compact flowchart
/// scene paints node fills from `mainBkg` and ignores `primaryColor` for
/// the fill (staging it to white), which made dark-theme node labels
/// invisible (MERMAID-CONTRAST, VIS probe 10 Dec 2026,
/// `/tmp/opencode/lh-vis/REPORT.md` §6). `primaryColor` still feeds the
/// families/roles that do read it.
/// | `surface_alt` (`--pele-surface-alt`) | `secondaryColor` |
/// | `fg` (`--pele-fg`) | `primaryTextColor`, `textColor` |
/// | `line` (`--pele-line`) | `lineColor` |
/// | `accent` (`--pele-accent`) | `primaryBorderColor` |
/// | `font` (`--pele-font`) | `fontFamily` |
///
/// `muted`, `border`, `font_mono`, and `radius` have no direct classic
/// `themeVariables` slot used by this wrapper; they are carried so the
/// snapshot stays a faithful mirror of the oracle token set and the cache
/// key (`cache_key`) notices any change. Native-preset families may ignore
/// `themeVariables` entirely (spike: native Studio presets jump geometry
/// light→dark and do not take classic variables) — the wrapper never maps
/// house themes onto native presets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MermaidTheme {
    /// `--pele-bg` (`var(--background)`).
    pub bg: String,
    /// `--pele-fg` (`var(--foreground)`).
    pub fg: String,
    /// `--pele-muted` (`var(--muted-foreground)`).
    pub muted: String,
    /// `--pele-line` (`var(--lh-line-strong)`).
    pub line: String,
    /// `--pele-surface` (`var(--card)`).
    pub surface: String,
    /// `--pele-surface-alt` (`var(--accent)` hover surface).
    pub surface_alt: String,
    /// `--pele-border` (`var(--border)`).
    pub border: String,
    /// `--pele-accent` (`var(--lh-accent)`).
    pub accent: String,
    /// `--pele-font` (`var(--font-prose)`).
    pub font: String,
    /// `--pele-font-mono` (`var(--font-mono)`).
    pub font_mono: String,
    /// `--pele-radius` (`var(--radius)`).
    pub radius: String,
}

impl MermaidTheme {
    /// Stable cache-key fragment: every token participates, so any token
    /// change is a different cache entry (spike duty 4: "cache key includes
    /// theme").
    pub fn cache_key(&self) -> String {
        [
            self.bg.as_str(),
            self.fg.as_str(),
            self.muted.as_str(),
            self.line.as_str(),
            self.surface.as_str(),
            self.surface_alt.as_str(),
            self.border.as_str(),
            self.accent.as_str(),
            self.font.as_str(),
            self.font_mono.as_str(),
            self.radius.as_str(),
        ]
        .join("|")
    }

    /// Whether any mapped token is set (drives `themeVariables` emission).
    pub fn has_variables(&self) -> bool {
        !self.bg.is_empty()
            || !self.surface.is_empty()
            || !self.surface_alt.is_empty()
            || !self.fg.is_empty()
            || !self.line.is_empty()
            || !self.accent.is_empty()
            || !self.font.is_empty()
    }
}

/// Per-render holder context supplied by the Markdown layer.
///
/// parity: `components/md-blocks.tsx:166,185` (per spike
/// `spec/spikes/merman.md:20`) caps the holder at
/// `em = naturalWidth / 16` so diagrams track the prose size; the divisor
/// is this struct's `font_size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderContext {
    /// Chart base font size in px; the oracle pins 16
    /// (`mermaid-render.ts:38,45`). Also emitted as the frontmatter
    /// `config.fontSize`, except non-integral values fall back to 16 there
    /// (merman expects a number; the holder divisor still uses the exact
    /// value). Default: [`FONT_SIZE_PX`].
    pub font_size: f64,
    /// When true (default), heuristic incomplete-fence shapes (header-only,
    /// dangling edge operator, unterminated quote on the last line) return
    /// [`crate::RenderOutcome::IncompleteFence`] instead of reaching
    /// merman. The Markdown layer's fence-closed check is authoritative
    /// (spike duty 5); this gate is the second line so a partial fence is
    /// never fed to the engine — notably header-only, which merman would
    /// happily render as an empty 16×16 diagram (`spec/spikes/merman.md:80-81`).
    /// Set false for settled content whose last line legitimately trips a
    /// heuristic; merman's own verdict (render vs typed parse error) then
    /// decides.
    pub enforce_incomplete_gate: bool,
}

impl Default for RenderContext {
    fn default() -> Self {
        Self {
            font_size: FONT_SIZE_PX,
            enforce_incomplete_gate: true,
        }
    }
}

impl RenderContext {
    /// Effective holder divisor: a non-finite or non-positive font size
    /// falls back to the oracle-pinned 16 instead of dividing by zero.
    pub fn effective_font_size(&self) -> f64 {
        if self.font_size.is_finite() && self.font_size > 0.0 {
            self.font_size
        } else {
            FONT_SIZE_PX
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_covers_every_token() {
        let base = MermaidTheme::default();
        assert!(!base.has_variables());
        let a = MermaidTheme {
            bg: "#ffffff".into(),
            ..MermaidTheme::default()
        };
        let b = MermaidTheme {
            bg: "#000000".into(),
            ..a.clone()
        };
        assert_ne!(a.cache_key(), b.cache_key());
        assert_ne!(a.cache_key(), base.cache_key());
        // Unmapped tokens still bust the cache (snapshot fidelity).
        let c = MermaidTheme {
            radius: "4px".into(),
            ..a.clone()
        };
        assert_ne!(a.cache_key(), c.cache_key());
    }

    #[test]
    fn context_defaults_match_oracle_pin() {
        // parity: learnharness/components/mermaid-render.ts:38,45
        let ctx = RenderContext::default();
        assert_eq!(ctx.font_size, 16.0);
        assert_eq!(ctx.effective_font_size(), 16.0);
        assert_eq!(
            RenderContext {
                font_size: 0.0,
                ..ctx
            }
            .effective_font_size(),
            16.0
        );
        assert_eq!(
            RenderContext {
                font_size: f64::NAN,
                ..ctx
            }
            .effective_font_size(),
            16.0
        );
    }
}

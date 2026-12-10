//! App wrappers for the graph HTTP surface (H3g): the live-physics
//! positions commit, the manual extraction admission, and the graph
//! render-settings persistence.
//!
//! TS: `commitPositions` (`src/server/commit-positions.ts:34-71`),
//! `extraction.startExtraction` (`src/agent/subagents/extraction.ts:1368-1438`)
//! behind `POST /api/graph/coverage/extract`, and
//! `readRenderSettings`/`writeRenderSettings`
//! (`src/store/render-settings.ts:20-42`) behind
//! `GET`/`PUT /api/graph/render-settings`. Spec 03 Appendix A.
//!
//! The heavy lifting lives in `crate::extraction` (`App::commit_positions`,
//! `App::start_extraction`); these wrappers are the route-facing names,
//! plus the render-settings file IO, which has no other home yet.

use serde_json::Value;

use crate::app::{App, AppError};
use crate::extraction::{AdmissionError, StartOutcome};

impl App {
    /// Commit the live-physics drag rest state (`PUT
    /// /api/graph/positions`): sanitize to known view ids with finite,
    /// clamped coordinates, persist, and absorb any mid-drag growth
    /// with one settle. Returns the sanitized map as persisted
    /// (pre-settle). parity: `commitPositions`
    /// (`src/server/commit-positions.ts:34-71`).
    pub async fn graph_commit_positions(
        &self,
        payload: &Value,
    ) -> Result<serde_json::Map<String, Value>, AppError> {
        self.commit_positions(payload).await
    }

    /// Admit one manual extraction run (`POST
    /// /api/graph/coverage/extract`). parity: `extraction.startExtraction`
    /// (`src/agent/subagents/extraction.ts:1368-1438`).
    pub async fn start_manual_extraction(
        &self,
        chat_id: &str,
    ) -> Result<StartOutcome, AdmissionError> {
        self.start_extraction(chat_id).await
    }

    /// The persisted render settings, or `None` on first boot / an
    /// unreadable or corrupt file (the caller keeps in-memory
    /// defaults). A newer graph-format stamp refuses exactly like the
    /// other graph reads. parity: `readRenderSettings`
    /// (`src/store/render-settings.ts:20-33`).
    pub fn read_graph_render_settings(
        &self,
    ) -> Result<Option<lh_core::render_settings::GraphRenderSettings>, AppError> {
        let graph = &self.inner.graph;
        graph
            .assert_format()
            .map_err(|e| AppError::Store(e.to_string()))?;
        let path = graph.graph_dir().join("render-settings.json");
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => return Ok(None), // never booted / unreadable → null
        };
        match lh_store::parse_ts_json(&String::from_utf8_lossy(&bytes)) {
            Ok(parsed) => Ok(Some(lh_core::render_settings::sanitize_render_settings(
                &parsed,
            ))),
            Err(_) => Ok(None), // corrupt → null, never crash the view
        }
    }

    /// Persist render settings (sanitized, tab-indented, atomic; the
    /// write stamps the graph family lazily). Returns what was
    /// written. parity: `writeRenderSettings`
    /// (`src/store/render-settings.ts:36-42`).
    pub fn write_graph_render_settings(
        &self,
        raw: &Value,
    ) -> Result<lh_core::render_settings::GraphRenderSettings, AppError> {
        let settings = lh_core::render_settings::sanitize_render_settings(raw);
        let graph = &self.inner.graph;
        graph
            .ensure_format()
            .map_err(|e| AppError::Store(e.to_string()))?;
        let path = graph.graph_dir().join("render-settings.json");
        lh_store::write_json_atomic(&path, &settings.to_value(), None)
            .map_err(|e| AppError::Store(e.to_string()))?;
        Ok(settings)
    }
}

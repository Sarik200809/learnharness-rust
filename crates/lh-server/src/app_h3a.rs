//! App seams for the H3a HTTP surface (`GET /api/jobs`,
//! `GET /api/activity`, `POST /api/activity/abort`). parity:
//! `app/api/jobs/route.ts`, `app/api/activity/route.ts`,
//! `app/api/activity/abort/route.ts`, `src/server/observability.ts`
//! (`activityFeed`), `src/server/plugin-worker-activity.ts`
//! (`abortPluginWorkerActivity`), `src/server/turn-runs.ts`
//! (`abortTurn`) — spec 03 §4.7-4.8, Appendix A.
//!
//! The job slice (`App::activity_feed`), the per-chat list
//! (`App::list_jobs`), extraction statuses/abort
//! (`App::extraction_statuses` / `App::abort_extraction`) and
//! `graphRevision` already live on `App`; this module adds only the
//! two seams with no existing home: the plugin-worker activity
//! projection/abort and the turn abort outcome.

use std::sync::Arc;

use lh_core::jobs::JobUsage;

use crate::plugin_host::{WorkerActivity, WorkerRegistry};
use crate::App;

/// One standalone plugin worker joined for the activity dock. TS
/// `ActivityPluginWorker` (`src/server/observability.ts:59-62`): the
/// live metadata row plus the plugin identity/title and the
/// read-time cost + catalog context limit the feed projects onto it
/// (`observability.ts:131-135`).
#[derive(Debug, Clone)]
pub struct ActivityPluginWorker {
    /// The live metadata row (queued/running only).
    pub row: WorkerActivity,
    /// Owning plugin id (`""` for the host-global registry).
    pub plugin_id: String,
    /// Display name for the title: the manifest `name` (TS passes
    /// `manifest.name` as `pluginName`, `src/server/plugins.ts:66-69`),
    /// falling back to the plugin id.
    pub plugin_name: String,
    /// TS `costUsd`: `jobCost` over the row's usage, never stored.
    pub cost_usd: Option<f64>,
    /// TS `contextLimit`: the usage model's live catalog window.
    pub context_limit: Option<u64>,
}

impl App {
    /// Live plugin-worker rows across every registry, oldest
    /// `createdAt` first. TS: `pluginWorkerActivities`
    /// (`src/server/plugin-worker-activity.ts:60-63`) over every
    /// active plugin service, joined in `activityFeed`
    /// (`observability.ts:131-135`: cost + context limit, then the
    /// `createdAt` sort). The Rust host keeps one registry per
    /// loaded plugin plus the host-global background-tool seam
    /// (`App::plugin_workers`); both project through
    /// `WorkerRegistry::worker_activity`.
    pub fn plugin_worker_activities(&self) -> Vec<ActivityPluginWorker> {
        let catalog = self.price_catalog();
        let mut registries: Vec<(String, String, Arc<WorkerRegistry>)> = Vec::new();
        let global = self.plugin_workers();
        let global_id = global.plugin_id().to_string();
        registries.push((global_id.clone(), global_id, global));
        for info in self.plugin_host().list_cached() {
            if let Some(registry) = self.plugin_worker_registry(&info.id) {
                let plugin_name = info.name().unwrap_or(&info.id).to_string();
                registries.push((info.id, plugin_name, registry));
            }
        }
        let mut out: Vec<ActivityPluginWorker> = Vec::new();
        for (plugin_id, plugin_name, registry) in registries {
            for row in registry.worker_activity() {
                let usage: Option<JobUsage> = row
                    .usage
                    .as_ref()
                    .and_then(|value| serde_json::from_value(value.clone()).ok());
                let cost_usd = catalog.job_cost(usage.as_ref());
                let context_limit = usage
                    .as_ref()
                    .and_then(|usage| catalog.context_window(&usage.model));
                out.push(ActivityPluginWorker {
                    row,
                    plugin_id: plugin_id.clone(),
                    plugin_name: plugin_name.clone(),
                    cost_usd,
                    context_limit,
                });
            }
        }
        out.sort_by(|a, b| a.row.created_at.cmp(&b.row.created_at));
        out
    }

    /// Abort one live plugin-worker activity by its namespaced id
    /// (`${pluginId}:${taskId}`). TS: `abortPluginWorkerActivity`
    /// (`src/server/plugin-worker-activity.ts:65-74`): no colon (or a
    /// leading one) is not an activity id; only a currently-live row
    /// of the named plugin's registry may be cancelled; storage /
    /// cancellation failures propagate rather than reporting the
    /// task absent. Returns `false` for every not-found shape.
    pub fn abort_plugin_worker_activity(&self, id: &str) -> Result<bool, String> {
        let Some(separator) = id.find(':') else {
            return Ok(false);
        };
        if separator < 1 {
            return Ok(false);
        }
        let (plugin_id, task_id) = id.split_at(separator);
        let task_id = &task_id[1..];
        let registry = match self.plugin_worker_registry(plugin_id) {
            Some(registry) => registry,
            None => {
                let global = self.plugin_workers();
                if global.plugin_id() == plugin_id {
                    global
                } else {
                    return Ok(false);
                }
            }
        };
        if !registry
            .worker_activity()
            .iter()
            .any(|row| row.task_id == task_id)
        {
            return Ok(false);
        }
        registry.cancel(task_id)?;
        Ok(true)
    }

    /// Abort the running turn for a chat. TS: `abortTurn`
    /// (`src/server/turn-runs.ts:85-90`): `false` when no turn is
    /// running (the route's honest 409), otherwise the running
    /// turn's handle is aborted and partial output settles through
    /// the usual path.
    pub async fn abort_turn(&self, chat_id: &str) -> bool {
        if !self.is_running(chat_id) {
            return false;
        }
        let _ = self.abort(chat_id).await;
        true
    }
}

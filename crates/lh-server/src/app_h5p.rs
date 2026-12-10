//! App wrappers for the plugin HTTP surface (H5p): the cached package
//! list, the transport catalog extras (directory, conflicts, community
//! mode error, catalog-uninstallable ids), the explicit refresh, and
//! asset serving.
//!
//! TS: `PluginTransportHost` (`src/server/plugin-transport.ts:6-18`)
//! over `createPluginHost` (`src/server/plugin-host.ts`): `list`
//! (:746-749, cached — no rescan), `refresh` (:864, rescan),
//! `conflicts` (:745), `communityEnabled` (:750),
//! `communityModeError` (:751), `catalogUninstallableIds` (:754-759),
//! `asset` (:892-907). Spec 03 Appendix A, spec 05 §2.2.
//!
//! The heavy lifting lives in `crate::plugin_host::PluginHost`; these
//! wrappers are the route-facing names the `lh-http` plugin routes
//! call, next to the existing `App::list_plugins` /
//! `set_plugin_enabled` / `set_community_plugins_enabled` /
//! `plugin_community_enabled` / `call_plugin` surface in `app.rs`.

use std::path::PathBuf;

use lh_core::plugins::PluginInfo;

use crate::app::App;
use crate::plugin_host::{AssetData, HostError, PluginConflict};

impl App {
    /// The discovered package infos without rescanning. TS: host
    /// `list` (`plugin-host.ts:746-749`) — new folders appear only
    /// after a refresh (or a setEnabled, which discovers first).
    pub fn plugin_list_cached(&self) -> Vec<PluginInfo> {
        self.plugin_host().list_cached()
    }

    /// Rescan both roots and return the fresh infos. TS: host
    /// `refresh` (`plugin-host.ts:864`, initialize + discover).
    pub async fn refresh_plugins(&self) -> Result<Vec<PluginInfo>, HostError> {
        self.plugin_host().discover().await
    }

    /// Skipped community packages colliding with a reserved Core id.
    /// TS: host `conflicts` (`plugin-host.ts:745`).
    pub fn plugin_conflicts(&self) -> Vec<PluginConflict> {
        self.plugin_host().conflicts()
    }

    /// The last community-mode persistence failure, if any. TS: host
    /// `communityModeError` (`plugin-host.ts:751`); `None` is TS
    /// `undefined` (the key drops out of the catalog JSON).
    pub fn plugin_community_mode_error(&self) -> Option<String> {
        self.plugin_host().community_mode_error()
    }

    /// The community plugins directory reported by the transport
    /// catalog. TS: `pluginDirectory` (`src/server/plugins.ts:27`,
    /// `<data>/plugins`) handed to `createPluginTransport`
    /// (`plugins.ts:122`).
    pub fn plugin_directory(&self) -> PathBuf {
        self.plugin_host().roots().community_dir.clone()
    }

    /// Catalog-installed packages a Browse uninstall could remove.
    /// TS: host `catalogUninstallableIds` (`plugin-host.ts:754-759`).
    ///
    /// The Rust host has no catalog install/uninstall surface yet
    /// (community catalog is deferred, P4 — spec 05 §3), so no package
    /// can qualify through this build: always empty, matching the
    /// transport's `?? []` fallback (`plugin-transport.ts:35`).
    pub fn plugin_catalog_uninstallable_ids(&self) -> Vec<String> {
        Vec::new()
    }

    /// Serve one allowlisted asset file from the discovered package
    /// snapshot. TS: host `asset` (`plugin-host.ts:892-907`): only the
    /// manifest `main`/`styles` entries and files under `assets/`;
    /// never `backend`, never `data/`.
    pub fn plugin_asset(&self, id: &str, segments: &[String]) -> Result<AssetData, HostError> {
        self.plugin_host().asset(id, segments)
    }
}

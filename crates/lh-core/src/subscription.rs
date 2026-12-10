//! Subscription request-cycle scope types (S1 seams only).
//!
//! TS: `src/agent/subscription-request-cycle.ts` (the per-turn admission
//! state machine), `src/agent/subscription-connections.ts` (the
//! connection facade), `src/core/contracts/subscriptions.ts` and
//! `src/core/contracts/chatgpt.ts` (the status contracts). Design:
//! `spec/spikes/subscription-cycle.md` §1, §2, §4 (batch S1).
//!
//! S1 scope law: these are pure types plus a DISABLED registry skeleton.
//! Nothing dispatches, leases, or gates on them yet in production — the
//! registry flip (enabling live connection state) lands with the S2
//! sidecar streams and the S3 control plane (brief §4). The one
//! production consumer is the compaction `canStart` consent half
//! (`lh-server`), which reads the disabled registry and therefore keeps
//! today's subscription refusal exactly.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::messages::{native_input_cause, NativeInputCause};

/// parity: learnharness/src/agent/subscription-connections.ts:5 — the
/// ChatGPT logical provider id.
pub const CHATGPT_PROVIDER: &str = "chatgpt";

/// parity: learnharness/src/core/contracts/subscriptions.ts:7-10 —
/// `NATIVE_SUBSCRIPTIONS` as `(providerId, logicalId)` pairs. The SDK
/// provider ids stay distinct from the persisted logical routes.
pub const NATIVE_SUBSCRIPTIONS: [(&str, &str); 2] = [
    ("github-copilot", "github-copilot-subscription"),
    ("xai", "xai-subscription"),
];

/// parity: learnharness/src/agent/subscription-bridge.ts:16-18 —
/// `nativeSubscriptionId`: logical id → SDK provider id, if native.
pub fn native_subscription_id(logical_id: &str) -> Option<&'static str> {
    NATIVE_SUBSCRIPTIONS
        .iter()
        .find(|(_, logical)| *logical == logical_id)
        .map(|(provider_id, _)| *provider_id)
}

/// The inverse map: SDK provider id → logical id, if native.
/// parity: learnharness/src/core/contracts/subscriptions.ts:7-10.
pub fn native_subscription_logical_id(provider_id: &str) -> Option<&'static str> {
    NATIVE_SUBSCRIPTIONS
        .iter()
        .find(|(pid, _)| *pid == provider_id)
        .map(|(_, logical)| *logical)
}

/// parity: learnharness/src/agent/subscription-connections.ts:5 —
/// `isSubscriptionProvider`: `chatgpt` plus the two native logical ids.
/// Claude Code is NOT a subscription provider (brief §1.1, §3.6).
pub fn is_subscription_provider(provider: &str) -> bool {
    provider == CHATGPT_PROVIDER || native_subscription_id(provider).is_some()
}

/// parity: learnharness/src/agent/subscription-request-cycle.ts:5 —
/// `AdmissionScope`. The shared shape both bridges capture before
/// leasing (ChatGPT: account id; native: connection id — see
/// `subscriptionAdmissionScope`, subscription-bridge.ts:115-117).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdmissionScope {
    pub account_id: String,
    pub epoch: u64,
    pub authority_revision: u64,
    pub selected_model_id: String,
}

/// parity: learnharness/src/agent/subscription-request-cycle.ts:6 —
/// `NoDispatchKind`: how a never-dispatched request was denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoDispatchKind {
    Background,
    All,
    Other,
}

/// parity: learnharness/src/core/contracts/subscriptions.ts:50-56 —
/// `NativeSubscriptionScope` (the native bridge's fuller scope; the
/// shared cycle sees it only through [`AdmissionScope`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSubscriptionScope {
    pub provider_id: String,
    pub connection_id: String,
    pub epoch: u64,
    pub authority_revision: u64,
    pub selected_model_id: String,
}

impl From<&NativeSubscriptionScope> for AdmissionScope {
    /// parity: learnharness/src/agent/subscription-bridge.ts:115-117 —
    /// `subscriptionAdmissionScope`: the connection id rides as the
    /// shared scope's account id.
    fn from(scope: &NativeSubscriptionScope) -> Self {
        Self {
            account_id: scope.connection_id.clone(),
            epoch: scope.epoch,
            authority_revision: scope.authority_revision,
            selected_model_id: scope.selected_model_id.clone(),
        }
    }
}

/// parity: learnharness/src/core/contracts/subscriptions.ts:29-42 —
/// `NativeSubscriptionStatus`, minus the `interaction` leg (the
/// sidecar control-plane surface, S3 under Option A) and `committing`
/// kept optional exactly as TS marks it. Field order and camelCase
/// names mirror the TS interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSubscriptionStatus {
    pub provider_id: String,
    pub available: bool,
    pub connected: bool,
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committing: Option<bool>,
    pub allow_background_use: bool,
    pub connection_id: Option<String>,
    pub epoch: u64,
    pub authority_revision: u64,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One ChatGPT account row. parity:
/// learnharness/src/core/contracts/chatgpt.ts:8-13.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatGptAccount {
    pub id: String,
    pub email: String,
    pub registration: String,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_enabled: Option<bool>,
    /// Missing means unknown, not eligible (chatgpt.ts:10-12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_sign_in_again: Option<bool>,
}

/// parity: learnharness/src/core/contracts/chatgpt.ts:2-16 —
/// `ChatGPTStatus` (client-safe status only; credentials never enter
/// this contract). `error` is `string | null` in TS; `Option<String>`
/// carries both spellings exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatGptStatus {
    pub available: bool,
    pub pending: bool,
    pub allow_background_use: bool,
    pub active_id: Option<String>,
    pub accounts: Vec<ChatGptAccount>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_error: Option<String>,
}

/// The registry read-model the consent predicate reads (brief §2.3):
/// per subscription provider, just connected + background consent.
/// TS derives the same pair inside each bridge
/// (`chatGPTBackgroundAllowed`, chatgpt-bridge.ts:85;
/// `nativeSubscriptionBackgroundAllowed`, subscription-bridge.ts:101).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionConnectionStatus {
    pub connected: bool,
    pub allow_background_use: bool,
}

impl SubscriptionConnectionStatus {
    /// The not-connected default: refuse background (TS bridges'
    /// unavailable state — chatgpt-bridge.ts:17, subscription-bridge
    /// absent-status reads).
    pub fn unavailable() -> Self {
        Self {
            connected: false,
            allow_background_use: false,
        }
    }

    /// parity: learnharness/src/agent/chatgpt-bridge.ts:85 and
    /// subscription-bridge.ts:101 — connected AND consent granted.
    /// (TS additionally requires the bridge runtime to be connected;
    /// in Rust that half is the registry's `enabled` gate.)
    pub fn background_allowed(&self) -> bool {
        self.connected && self.allow_background_use
    }
}

impl From<&NativeSubscriptionStatus> for SubscriptionConnectionStatus {
    /// parity: learnharness/src/agent/subscription-bridge.ts:97-101 —
    /// `nativeSubscriptionConnected`: available && connected &&
    /// a connection id (runtime half folded into registry enabled).
    fn from(status: &NativeSubscriptionStatus) -> Self {
        Self {
            connected: status.available && status.connected && status.connection_id.is_some(),
            allow_background_use: status.allow_background_use,
        }
    }
}

/// The disabled subscription-connection registry (S1 skeleton, brief
/// §4): a provider-keyed read-model that compiles and is wired nowhere
/// behaviorally beyond the compaction consent half reading it in its
/// disabled state. While `enabled` is false every query answers as if
/// no connection exists — subscription providers refuse background,
/// exactly today's narrowing. The S3 flip constructs it enabled from
/// live bridge snapshots; until then it must stay inert.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubscriptionConnectionRegistry {
    enabled: bool,
    statuses: BTreeMap<String, SubscriptionConnectionStatus>,
}

impl SubscriptionConnectionRegistry {
    /// The S1 production state: flip OFF, no statuses.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            statuses: BTreeMap::new(),
        }
    }

    /// The fake/live seam: an ENABLED registry preloaded with
    /// per-provider statuses. Production constructs this only when
    /// the S3 flip lands; tests use it with injected fake state (no
    /// real credentials, brief DD-8).
    pub fn enabled_with_statuses(
        statuses: impl IntoIterator<Item = (impl Into<String>, SubscriptionConnectionStatus)>,
    ) -> Self {
        Self {
            enabled: true,
            statuses: statuses
                .into_iter()
                .map(|(provider, status)| (provider.into(), status))
                .collect(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Record one provider's status. Stored even while disabled, but
    /// inert: queries gate on `enabled`, so a disabled registry never
    /// admits background use no matter what was recorded.
    pub fn record(&mut self, provider: &str, status: SubscriptionConnectionStatus) {
        self.statuses.insert(provider.to_string(), status);
    }

    /// parity: learnharness/src/agent/subscription-connections.ts:6-9 —
    /// `subscriptionConnected` (runtime-connected half folded into
    /// `enabled`; unknown provider or absent status ⇒ not connected).
    pub fn subscription_connected(&self, provider: &str) -> bool {
        self.enabled
            && is_subscription_provider(provider)
            && self
                .statuses
                .get(provider)
                .is_some_and(|status| status.connected)
    }

    /// parity: learnharness/src/agent/subscription-connections.ts:11-15
    /// — `connectionBackgroundAllowed`: ordinary API connections have
    /// no consent gate (`true`); a subscription provider needs its
    /// recorded status connected && consenting. `None` (no provider
    /// resolved) reads as an ordinary connection, matching TS's
    /// `provider ? … : true` for the native leg and the `chatgpt`
    /// string compare never matching `undefined`.
    pub fn connection_background_allowed(&self, provider: Option<&str>) -> bool {
        match provider {
            None => true,
            Some(provider) if !is_subscription_provider(provider) => true,
            Some(provider) => {
                self.enabled
                    && self
                        .statuses
                        .get(provider)
                        .is_some_and(SubscriptionConnectionStatus::background_allowed)
            }
        }
    }
}

// ─── request-purpose accounting (cycle prepare, S1 slice) ───────────────────

/// parity: learnharness/src/agent/subscription-request-cycle.ts:22,69-82
/// — the shared `purpose` the teacher agent and cycle mutate together
/// (`teacher-agent.ts:407-422` in TS). `background` starts as the
/// run's inherited classification; unseen automatic input flips it on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RequestPurpose {
    pub background: bool,
}

/// The unseen-input classification `prepare()` computes over one
/// request's messages (subscription-request-cycle.ts:73-78): the
/// automatic ids among the not-yet-seen, and whether any learner
/// input appeared. A missing/unrecognized id never grants foreground
/// (teacher-agent.ts:418) — `native_input_cause` already encodes that
/// as `Unrecognizable`, which contributes neither flag here.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnseenInputClassification {
    pub automatic_ids: HashSet<String>,
    pub learner_seen: bool,
}

/// parity: learnharness/src/agent/subscription-request-cycle.ts:73-78
/// — classify each message whose id is not in `seen_ids` by
/// `nativeInputCause` against its preceding history.
pub fn classify_unseen_inputs(
    messages: &[Value],
    seen_ids: &HashSet<String>,
) -> UnseenInputClassification {
    let mut classification = UnseenInputClassification::default();
    for (index, message) in messages.iter().enumerate() {
        let Some(id) = message.get("id").and_then(Value::as_str) else {
            continue;
        };
        if seen_ids.contains(id) {
            continue;
        }
        match native_input_cause(message, &messages[..index]) {
            NativeInputCause::Automatic => {
                classification.automatic_ids.insert(id.to_string());
            }
            NativeInputCause::Learner => classification.learner_seen = true,
            NativeInputCause::Neutral | NativeInputCause::Unrecognizable => {}
        }
    }
    classification
}

/// parity: learnharness/src/agent/subscription-request-cycle.ts:39-41,54-55,81
/// — the `foregroundOwed` accounting: seeded at construction, sticky
/// once owed, cleared only by a successful dispatch (S2). `inherited_
/// background` is the purpose at cycle construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundOwedAccounting {
    foreground_owed: bool,
    inherited_background: bool,
}

impl ForegroundOwedAccounting {
    pub fn new(foreground_owed: bool, purpose: &RequestPurpose) -> Self {
        Self {
            foreground_owed,
            inherited_background: purpose.background,
        }
    }

    pub fn foreground_owed(&self) -> bool {
        self.foreground_owed
    }

    pub fn inherited_background(&self) -> bool {
        self.inherited_background
    }

    /// parity: learnharness/src/agent/subscription-request-cycle.ts:79-81
    /// — one `prepare()` pass: any automatic unseen input flips the
    /// shared purpose to background; foreground is owed when a learner
    /// input appeared, or when the cycle did not inherit background
    /// and the retained (non-automatic) request needs a continuation.
    /// `needs_continuation` is passed in: TS computes it over the
    /// retained messages with `needsContinuation`
    /// (native-messages.ts:1065), whose port rides the S2 cycle.
    pub fn note_prepare(
        &mut self,
        classification: &UnseenInputClassification,
        needs_continuation: bool,
        purpose: &mut RequestPurpose,
    ) {
        if !classification.automatic_ids.is_empty() {
            purpose.background = true;
        }
        self.foreground_owed |=
            classification.learner_seen || (!self.inherited_background && needs_continuation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(connected: bool, allow_background_use: bool) -> SubscriptionConnectionStatus {
        SubscriptionConnectionStatus {
            connected,
            allow_background_use,
        }
    }

    // parity: learnharness/src/agent/subscription-connections.ts:5,11-15
    // — spec spikes/subscription-cycle.md §2.1: BYOK always allowed,
    // subscription needs connected && consent, absent ⇒ refuse.
    #[test]
    fn connection_background_allowed_matrix() {
        let disabled = SubscriptionConnectionRegistry::disabled();
        let enabled_empty = SubscriptionConnectionRegistry::enabled_with_statuses([] as [(
            &str,
            SubscriptionConnectionStatus,
        );
            0]);
        let connected_allowed = SubscriptionConnectionRegistry::enabled_with_statuses([
            ("chatgpt", status(true, true)),
            ("github-copilot-subscription", status(true, true)),
            ("xai-subscription", status(true, true)),
        ]);
        let connected_no_consent = SubscriptionConnectionRegistry::enabled_with_statuses([(
            "chatgpt",
            status(true, false),
        )]);
        let consent_not_connected = SubscriptionConnectionRegistry::enabled_with_statuses([(
            "chatgpt",
            status(false, true),
        )]);

        for registry in [&disabled, &enabled_empty, &connected_allowed] {
            assert!(registry.connection_background_allowed(None));
            assert!(registry.connection_background_allowed(Some("openai")));
            assert!(registry.connection_background_allowed(Some("claude-code")));
            assert!(registry.connection_background_allowed(Some("faux")));
        }
        // Disabled (production S1): subscription refuses even with a
        // recorded connected+consenting status — the flip stays OFF.
        let mut disabled_recorded = SubscriptionConnectionRegistry::disabled();
        disabled_recorded.record("chatgpt", status(true, true));
        assert!(!disabled_recorded.is_enabled());
        assert!(!disabled_recorded.connection_background_allowed(Some("chatgpt")));
        assert!(!disabled_recorded.subscription_connected("chatgpt"));

        // Enabled, absent status: refuse (TS not-connected default).
        assert!(!enabled_empty.connection_background_allowed(Some("chatgpt")));
        assert!(!enabled_empty.subscription_connected("chatgpt"));
        // Enabled, connected && consent: admit, all three logical ids.
        for provider in ["chatgpt", "github-copilot-subscription", "xai-subscription"] {
            assert!(
                connected_allowed.connection_background_allowed(Some(provider)),
                "{provider}"
            );
            assert!(
                connected_allowed.subscription_connected(provider),
                "{provider}"
            );
        }
        // Enabled, connected without consent: refuse background but
        // still connected.
        assert!(!connected_no_consent.connection_background_allowed(Some("chatgpt")));
        assert!(connected_no_consent.subscription_connected("chatgpt"));
        // Enabled, consent without connection: refuse both.
        assert!(!consent_not_connected.connection_background_allowed(Some("chatgpt")));
        assert!(!consent_not_connected.subscription_connected("chatgpt"));
    }

    // parity: learnharness/src/agent/subscription-connections.ts:5 —
    // exactly chatgpt + the two native logical ids; the SDK ids and
    // Claude Code are not subscription providers.
    #[test]
    fn subscription_provider_set_is_exact() {
        for provider in ["chatgpt", "github-copilot-subscription", "xai-subscription"] {
            assert!(is_subscription_provider(provider), "{provider}");
        }
        for provider in [
            "github-copilot",
            "xai",
            "claude-code",
            "openai",
            "faux",
            "custom",
            "",
        ] {
            assert!(!is_subscription_provider(provider), "{provider}");
        }
        assert_eq!(
            native_subscription_id("github-copilot-subscription"),
            Some("github-copilot")
        );
        assert_eq!(native_subscription_id("xai-subscription"), Some("xai"));
        assert_eq!(native_subscription_id("chatgpt"), None);
        assert_eq!(
            native_subscription_logical_id("xai"),
            Some("xai-subscription")
        );
    }

    // parity: learnharness/src/agent/subscription-request-cycle.ts:5-6 —
    // wire shapes are camelCase / lowercase exactly as TS serializes.
    #[test]
    fn scope_and_denial_wire_shapes() {
        let scope = AdmissionScope {
            account_id: "acct-1".into(),
            epoch: 3,
            authority_revision: 7,
            selected_model_id: "gpt-5".into(),
        };
        let v = serde_json::to_value(&scope).unwrap();
        assert_eq!(
            v,
            json!({"accountId": "acct-1", "epoch": 3, "authorityRevision": 7, "selectedModelId": "gpt-5"})
        );
        let back: AdmissionScope = serde_json::from_value(v).unwrap();
        assert_eq!(back, scope);

        assert_eq!(
            serde_json::to_value(NoDispatchKind::Background).unwrap(),
            json!("background")
        );
        assert_eq!(
            serde_json::to_value(NoDispatchKind::All).unwrap(),
            json!("all")
        );
        assert_eq!(
            serde_json::to_value(NoDispatchKind::Other).unwrap(),
            json!("other")
        );
        let kind: NoDispatchKind = serde_json::from_str("\"background\"").unwrap();
        assert_eq!(kind, NoDispatchKind::Background);

        // Native scope → shared scope (subscription-bridge.ts:115-117).
        let native = NativeSubscriptionScope {
            provider_id: "xai".into(),
            connection_id: "conn-9".into(),
            epoch: 1,
            authority_revision: 2,
            selected_model_id: "grok-4".into(),
        };
        let shared = AdmissionScope::from(&native);
        assert_eq!(shared.account_id, "conn-9");
        assert_eq!(shared.selected_model_id, "grok-4");
    }

    // parity: learnharness/src/agent/subscription-request-cycle.ts:73-81
    // — unseen classification + foregroundOwed accounting.
    #[test]
    fn prepare_accounting_mirrors_cycle() {
        let messages = vec![
            json!({"id": "seen_auto", "role": "custom", "customType": "probe-handoff"}),
            json!({"id": "auto1", "role": "custom", "customType": "subagent-steer"}),
            json!({"id": "learn1", "role": "user", "content": "hi"}),
            json!({"id": "mystery", "role": "custom", "customType": "unknown-kind"}),
            json!({"role": "user", "content": "no id"}),
        ];
        let seen: HashSet<String> = ["seen_auto".to_string()].into_iter().collect();
        let classification = classify_unseen_inputs(&messages, &seen);
        assert_eq!(classification.automatic_ids.len(), 1);
        assert!(classification.automatic_ids.contains("auto1"));
        assert!(classification.learner_seen);

        // Automatic input flips the shared purpose to background (:79).
        let mut purpose = RequestPurpose::default();
        let mut accounting = ForegroundOwedAccounting::new(false, &purpose);
        accounting.note_prepare(&classification, false, &mut purpose);
        assert!(purpose.background);
        // A learner input owes foreground (:81 first disjunct).
        assert!(accounting.foreground_owed());

        // Inherited background + needsContinuation alone owes nothing.
        let inherited = RequestPurpose { background: true };
        let mut accounting = ForegroundOwedAccounting::new(false, &inherited);
        let mut purpose = inherited;
        accounting.note_prepare(&UnseenInputClassification::default(), true, &mut purpose);
        assert!(!accounting.foreground_owed());
        assert!(purpose.background);

        // Foreground-inherited + needsContinuation owes foreground.
        let foreground = RequestPurpose::default();
        let mut accounting = ForegroundOwedAccounting::new(false, &foreground);
        let mut purpose = foreground;
        accounting.note_prepare(&UnseenInputClassification::default(), true, &mut purpose);
        assert!(accounting.foreground_owed());
        assert!(!purpose.background);
    }
}

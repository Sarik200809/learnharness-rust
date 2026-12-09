//! The per-turn compacted event log + live fan-out. TS:
//! `src/server/pi/ui-stream.ts:139-223` (the compaction law), subscriber
//! replay `:310-358`, slimming `:256-262` — spec 03 (live chat stream).
//!
//! Laws mirrored exactly:
//! - ONE log array: settled events append verbatim; slotted updates
//!   (`message_update` → key `"message"`, `tool_execution_update` →
//!   key `"tool:<toolCallId>"`, `:160-164`) keep only their LATEST
//!   snapshot, replaced in place at the slot's first-insertion index
//!   (`:172-179`). End events free the slot (`message_end` →
//!   `"message"`, `tool_execution_end` → its tool key, `:187-188`)
//!   but the retained snapshot stays in the log — replay is the log
//!   verbatim, slots interleaved at their first-insertion positions.
//! - Live fan-out coalesces slotted events to at most one frame per
//!   key per flush window (default 100ms, `LH_UPDATE_FLUSH_MS`); the
//!   pending queue preserves first-insertion order across keys
//!   (`:154-157,180-183,207-215`). A boundary (non-slotted) event
//!   flushes pending FIRST, then appends + broadcasts (`:189-193`).
//! - `message_update` is stored slim (`{type, message}` only — the
//!   sidecar's `delta` duplicate kind and any `assistantMessageEvent`
//!   copy are stripped at this seam, `:259-260`).
//! - Close flushes pending, then ends every subscriber (`:216-223`);
//!   a subscriber attaching after close still gets the full log
//!   (`:344-348`). `record` after close is a no-op (`:170`).
//! - Attach-then-replay is atomic under the state lock: the replay
//!   snapshot and the broadcast receiver are taken together, so no
//!   event can fall between them (the TS synchronous-stack law,
//!   `:338-345`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::broadcast;

/// Live fan-out capacity (slow views lag and drop to a refetch; the
/// compacted log replay stays exact regardless).
const LIVE_CAPACITY: usize = 1024;

struct TurnLogState {
    /// Settled events verbatim + latest slotted snapshot per run,
    /// interleaved at first-insertion indexes (TS `log`, :147).
    log: Vec<Value>,
    /// Coalesce key → index into `log` of the retained snapshot.
    slots: HashMap<String, usize>,
    /// Live coalescing queue: (key, latest event), first-insertion
    /// order preserved across keys (TS `pending`, :157).
    pending: Vec<(String, Value)>,
    sender: Option<broadcast::Sender<Value>>,
    closed: bool,
    flush_armed: bool,
}

/// One running turn's wire log. Create at claim, record every Pi
/// event, close at settle (TS `runPiTurn` handle, ui-stream.ts:130).
pub struct TurnLog {
    state: Mutex<TurnLogState>,
    flush_ms: u64,
}

fn coalesce_key(event: &Value) -> Option<String> {
    match event.get("type").and_then(Value::as_str) {
        Some("message_update") => Some("message".to_string()),
        Some("tool_execution_update") => Some(format!(
            "tool:{}",
            event
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )),
        _ => None,
    }
}

/// TS slimming (`ui-stream.ts:259-260`): the wire `message_update`
/// carries `{type, message}` only. The sidecar seam delivers
/// `{type, message, delta}` (pi-host `slimEvent`); strip `delta`
/// (and a copied `assistantMessageEvent` if one ever rides along) so
/// stored/broadcast frames equal the TS wire frames byte-for-byte.
fn slim(event: Value) -> Value {
    if event.get("type").and_then(Value::as_str) == Some("message_update") {
        if let Value::Object(mut obj) = event {
            obj.shift_remove("delta");
            obj.shift_remove("assistantMessageEvent");
            return Value::Object(obj);
        }
    }
    event
}

impl TurnLog {
    /// Production constructor: flush window from `LH_UPDATE_FLUSH_MS`
    /// (parsed at creation), default 100 (ui-stream.ts:131).
    pub fn new() -> Arc<Self> {
        let flush_ms = std::env::var("LH_UPDATE_FLUSH_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(100);
        Self::with_flush_ms(flush_ms)
    }

    pub fn with_flush_ms(flush_ms: u64) -> Arc<Self> {
        let (sender, _) = broadcast::channel(LIVE_CAPACITY);
        Arc::new(Self {
            state: Mutex::new(TurnLogState {
                log: Vec::new(),
                slots: HashMap::new(),
                pending: Vec::new(),
                sender: Some(sender),
                closed: false,
                flush_armed: false,
            }),
            flush_ms,
        })
    }

    /// Record one wire event (TS `send`, ui-stream.ts:169-194).
    /// Never blocks: pending insert is O(keys); the flush timer arms
    /// at most once per window.
    pub fn record(self: &Arc<Self>, event: Value) {
        let event = slim(event);
        let mut arm_timer = false;
        {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return;
            }
            if let Some(key) = coalesce_key(&event) {
                // Retention: replace-in-place the run's snapshot.
                match state.slots.get(&key) {
                    Some(&idx) => state.log[idx] = event.clone(),
                    None => {
                        let idx = state.log.len();
                        state.slots.insert(key.clone(), idx);
                        state.log.push(event.clone());
                    }
                }
                // Fan-out: coalesced — latest wins, position kept.
                match state.pending.iter_mut().find(|(k, _)| k == &key) {
                    Some(slot) => slot.1 = event,
                    None => state.pending.push((key, event)),
                }
                if !state.flush_armed {
                    state.flush_armed = true;
                    arm_timer = true;
                }
            } else {
                // Boundary: end events free their slot (:187-188),
                // pending precedes the boundary on the wire (:189-191).
                match event.get("type").and_then(Value::as_str) {
                    Some("message_end") => {
                        state.slots.remove("message");
                    }
                    Some("tool_execution_end") => {
                        state.slots.remove(&format!(
                            "tool:{}",
                            event
                                .get("toolCallId")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                        ));
                    }
                    _ => {}
                }
                flush_pending_locked(&mut state);
                state.log.push(event.clone());
                if let Some(sender) = &state.sender {
                    let _ = sender.send(event);
                }
            }
        }
        if arm_timer {
            // TS `armFlush` (:207-215): one timer per window; the
            // flush clears the armed flag under the lock.
            match tokio::runtime::Handle::try_current() {
                Ok(handle) => {
                    let this = Arc::clone(self);
                    handle.spawn(async move {
                        tokio::time::sleep(Duration::from_millis(this.flush_ms)).await;
                        this.flush_pending();
                    });
                }
                Err(_) => {
                    // No runtime (should not happen in production:
                    // on_event runs on the pi-client reader task):
                    // disarm so the next boundary/close flush still
                    // delivers everything pending.
                    self.state.lock().unwrap().flush_armed = false;
                }
            }
        }
    }

    /// Deliver the coalesced pending batch to live subscribers
    /// (broadcast only — the log already holds the snapshots).
    pub fn flush_pending(&self) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            flush_pending_locked(&mut state);
        }
    }

    /// TS `closeAll` (:216-223): flush pending, mark settled, end
    /// every subscriber. Idempotent; `record` afterwards is a no-op.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        flush_pending_locked(&mut state);
        state.closed = true;
        state.flush_armed = false;
        // Dropping the sender closes receivers after they drain.
        state.sender.take();
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    /// The compacted log verbatim (settled + latest slotted
    /// snapshots interleaved) — the TS replay body (`:345`).
    pub fn replay(&self) -> Vec<Value> {
        self.state.lock().unwrap().log.clone()
    }

    /// Attach-then-replay (TS `:344-348`): under one lock hold, clone
    /// the replay and subscribe the live receiver, so nothing falls
    /// between replay and live. After close, the receiver ends
    /// immediately (an exhausted channel).
    pub fn subscribe(&self) -> (Vec<Value>, broadcast::Receiver<Value>) {
        let state = self.state.lock().unwrap();
        let replay = state.log.clone();
        let rx = match &state.sender {
            Some(sender) => sender.subscribe(),
            None => {
                let (tx, rx) = broadcast::channel(1);
                drop(tx);
                rx
            }
        };
        (replay, rx)
    }
}

fn flush_pending_locked(state: &mut TurnLogState) {
    state.flush_armed = false;
    if state.pending.is_empty() {
        return;
    }
    let batch: Vec<Value> = state.pending.drain(..).map(|(_, v)| v).collect();
    if let Some(sender) = &state.sender {
        for event in &batch {
            let _ = sender.send(event.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ty(event: &Value) -> &str {
        event.get("type").and_then(Value::as_str).unwrap_or("")
    }

    fn types(events: &[Value]) -> Vec<&str> {
        events.iter().map(ty).collect()
    }

    // parity: ui-stream.ts:172-179 — multiple message_updates keep
    // only the latest snapshot, at its first-insertion position.
    #[tokio::test]
    async fn slot_compaction_replay_keeps_latest_at_first_position() {
        let log = TurnLog::with_flush_ms(60_000);
        log.record(json!({"type":"agent_start"}));
        log.record(json!({"type":"message_update","message":{"v":1}}));
        log.record(json!({"type":"message_update","message":{"v":2}}));
        log.record(json!({"type":"message_end","message":{"v":2}}));
        log.record(json!({"type":"agent_end"}));
        let replay = log.replay();
        assert_eq!(
            types(&replay),
            ["agent_start", "message_update", "message_end", "agent_end"]
        );
        assert_eq!(replay[1]["message"]["v"], 2, "latest snapshot wins");
    }

    // parity: ui-stream.ts:187-193 — the slot frees at message_end,
    // so the NEXT message's updates start a fresh log entry.
    #[tokio::test]
    async fn message_slot_frees_at_message_end() {
        let log = TurnLog::with_flush_ms(60_000);
        log.record(json!({"type":"message_update","message":{"v":1}}));
        log.record(json!({"type":"message_end","message":{"v":1}}));
        log.record(json!({"type":"message_update","message":{"v":9}}));
        let replay = log.replay();
        assert_eq!(
            types(&replay),
            ["message_update", "message_end", "message_update"]
        );
        assert_eq!(replay[2]["message"]["v"], 9);
    }

    // parity: ui-stream.ts:162,188 — tool slots key per toolCallId
    // and free at their own tool_execution_end only.
    #[tokio::test]
    async fn tool_slots_keyed_and_free_independently() {
        let log = TurnLog::with_flush_ms(60_000);
        log.record(json!({"type":"tool_execution_update","toolCallId":"t1","v":1}));
        log.record(json!({"type":"tool_execution_update","toolCallId":"t2","v":1}));
        log.record(json!({"type":"tool_execution_update","toolCallId":"t1","v":2}));
        log.record(json!({"type":"tool_execution_end","toolCallId":"t1"}));
        // t1 freed: a later t1 update is a fresh entry at the end.
        log.record(json!({"type":"tool_execution_update","toolCallId":"t1","v":3}));
        let replay = log.replay();
        assert_eq!(
            types(&replay),
            [
                "tool_execution_update",
                "tool_execution_update",
                "tool_execution_end",
                "tool_execution_update"
            ]
        );
        assert_eq!(replay[0]["v"], 2, "t1 replaced in place");
        assert_eq!(replay[1]["v"], 1, "t2 untouched");
        assert_eq!(replay[3]["v"], 3, "fresh t1 run appended");
    }

    // parity: ui-stream.ts:189-193 — pending flushes BEFORE the
    // boundary event reaches live subscribers.
    #[tokio::test]
    async fn pending_flushes_before_boundary_live() {
        let log = TurnLog::with_flush_ms(60_000);
        let (_replay, mut rx) = log.subscribe();
        log.record(json!({"type":"message_update","message":{"v":1}}));
        log.record(json!({"type":"message_end","message":{"v":1}}));
        let first = rx.recv().await.unwrap();
        let second = rx.recv().await.unwrap();
        assert_eq!(ty(&first), "message_update");
        assert_eq!(ty(&second), "message_end");
    }

    // parity: ui-stream.ts:154-157,207-215 — a burst inside one
    // flush window coalesces to a single live frame (latest wins).
    #[tokio::test]
    async fn burst_coalesces_to_one_live_frame() {
        let log = TurnLog::with_flush_ms(40);
        let (_replay, mut rx) = log.subscribe();
        for v in 1..=3 {
            log.record(json!({"type":"message_update","message":{"v":v}}));
        }
        // Inside the window nothing has fanned out yet.
        assert!(matches!(
            rx.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        tokio::time::sleep(Duration::from_millis(120)).await;
        let frame = rx.recv().await.unwrap();
        assert_eq!(frame["message"]["v"], 3);
        assert!(matches!(
            rx.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }

    // parity: ui-stream.ts:185-193 — settled events append and
    // broadcast verbatim, in order (agent_start … agent_end).
    #[tokio::test]
    async fn settled_events_verbatim_order() {
        let log = TurnLog::with_flush_ms(60_000);
        let (_replay, mut rx) = log.subscribe();
        for event in [
            json!({"type":"agent_start"}),
            json!({"type":"turn_start"}),
            json!({"type":"message_start","message":{"role":"assistant"}}),
            json!({"type":"turn_end"}),
            json!({"type":"agent_end","messages":[]}),
        ] {
            log.record(event);
        }
        let mut seen = Vec::new();
        for _ in 0..5 {
            seen.push(ty(&rx.recv().await.unwrap()).to_string());
        }
        assert_eq!(
            seen,
            [
                "agent_start",
                "turn_start",
                "message_start",
                "turn_end",
                "agent_end"
            ]
        );
        assert_eq!(
            types(&log.replay()),
            seen.iter().map(String::as_str).collect::<Vec<_>>()
        );
    }

    // parity: ui-stream.ts:259-260 — sidecar `delta` stripped; the
    // stored frame is exactly {type, message}.
    #[tokio::test]
    async fn message_update_slimmed_no_delta() {
        let log = TurnLog::with_flush_ms(60_000);
        log.record(json!({
            "type":"message_update",
            "message":{"role":"assistant","content":[]},
            "delta":"text_delta"
        }));
        let replay = log.replay();
        let keys: Vec<&str> = replay[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["type", "message"]);
    }

    // parity: ui-stream.ts:216-223,344-348 — close flushes pending
    // then ends subscribers; a post-close attach replays the log
    // with an immediately-closed receiver.
    #[tokio::test]
    async fn close_flushes_then_ends_and_postclose_replay() {
        let log = TurnLog::with_flush_ms(60_000);
        let (_replay, mut rx) = log.subscribe();
        log.record(json!({"type":"message_update","message":{"v":1}}));
        log.record(json!({"type":"agent_end"}));
        log.close();
        assert!(log.is_closed());
        // Pending preceded agent_end; channel then closed.
        assert_eq!(ty(&rx.recv().await.unwrap()), "message_update");
        assert_eq!(ty(&rx.recv().await.unwrap()), "agent_end");
        assert!(rx.recv().await.is_err());
        // record after close is a no-op (:170).
        log.record(json!({"type":"agent_start"}));
        assert_eq!(types(&log.replay()), ["message_update", "agent_end"]);
        // Post-close attach: full replay + dead receiver.
        let (replay, mut late_rx) = log.subscribe();
        assert_eq!(types(&replay), ["message_update", "agent_end"]);
        assert!(late_rx.recv().await.is_err());
    }

    // parity: ui-stream.ts:344-345 — attach-then-replay: a
    // subscriber created mid-run replays the compacted prefix and
    // then receives only what follows (no gap, no duplicate).
    #[tokio::test]
    async fn mid_run_subscribe_replay_then_live_no_gap() {
        let log = TurnLog::with_flush_ms(60_000);
        log.record(json!({"type":"agent_start"}));
        log.record(json!({"type":"message_update","message":{"v":1}}));
        let (replay, mut rx) = log.subscribe();
        assert_eq!(types(&replay), ["agent_start", "message_update"]);
        log.record(json!({"type":"message_end","message":{"v":1}}));
        assert_eq!(ty(&rx.recv().await.unwrap()), "message_update");
        assert_eq!(ty(&rx.recv().await.unwrap()), "message_end");
    }
}

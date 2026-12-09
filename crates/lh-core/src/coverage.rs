//! Extraction coverage — the pure core. THE TEACHER'S PROSE IS THE UNIT
//! (owner ruling, 2026-09-28): only assistant teacher prose — ordinary
//! text blocks and explicit `send_to_user` messages — counts. Everything
//! else (learner messages, thinking, other tool calls/results, markers)
//! is invisible: it neither opens nor joins a batch. "Covered" is by
//! construction exactly "what the extractor saw": one shared selection
//! (`user_facing_text_of`) feeds both the prompt material
//! (`teacher_prose_blocks`) and the fingerprint.
//!
//! TS: `src/core/coverage.ts`, with the selection helpers from
//! `src/core/native-messages.ts:153-198` and `CoverageEntry` from
//! `src/core/contracts/graph.ts:148-156` — spec 04 §2.1.
//!
//! Byte-parity notes (spec 04 R1):
//! - The fingerprint is the lowercase hex SHA-256 of the UTF-8 bytes of
//!   the exact ECMA `JSON.stringify([role, viewLines])` string. The
//!   escaping below is hand-rolled to that byte stream instead of
//!   trusting a JSON serializer: `"` `\` and C0 controls escaped
//!   (`\b \f \n \r \t`, else `\u00xx` lowercase hex), everything else —
//!   DEL, U+2028/U+2029, non-ASCII — emitted raw. Golden vectors in the
//!   tests pin this (they were produced with Node's own
//!   `JSON.stringify` + `createHash("sha256")` over the TS functions).
//! - JS strings are UTF-16: `viewTokens` counts UTF-16 code units of the
//!   joined view lines, via [`crate::compaction::utf16_len`].
//! - JS `String.trim` is not Rust's `str::trim`: it also trims U+FEFF
//!   and does not trim U+0085. All trimming here goes through
//!   [`crate::content_reader::trim_js`].
//! - Lone surrogates have no Rust `String` equivalent (spec 04 Q19):
//!   a chat file carrying e.g. `"\ud800"` fails `serde_json` parsing
//!   before coverage ever sees it. That representation decision belongs
//!   to the store layer; within valid scalar content this port is
//!   byte-exact.
//! - A missing role serializes as `null` (only matters for invisible
//!   slots). Non-string roles — impossible in a typed `LhMessage` —
//!   serialize via a small JSON.stringify mirror whose number
//!   formatting delegates to `serde_json` (exotic float magnitudes may
//!   differ from JS; ids/roles in real records are strings).
//!
//! Complexity mirrors TS exactly (no optimization yet; profile later
//! per AGENTS rule 8): `coverage_slots` fingerprints every message and
//! computes each message's view lines twice (once inside the
//! fingerprint, once for tokens), `covered_set` scans the whole
//! ledger, `batch_runs` is one greedy pass over the uncovered indexes.
//! All linear in transcript/ledger size.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::compaction::utf16_len;
use crate::content_reader::trim_js;
use crate::messages;

/// TS: `SEND_TO_USER_TOOL` (`native-messages.ts:153`).
pub const SEND_TO_USER_TOOL: &str = "send_to_user";

/// One `coverage.jsonl` ledger row: a message the extractor has seen,
/// by content fingerprint. Append-only; `uncovered` is derived by
/// diffing current fingerprints against these rows, never dual-tracked.
/// TS: `CoverageEntry` in `src/core/contracts/graph.ts:148-156`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageEntry {
    pub chat_id: String,
    /// sha256 of the message's view lines — "covered" means exactly this.
    pub fp: String,
    /// chars/4 estimate of the message's view — display + budgeting.
    pub tokens: u64,
    /// ISO — when this message's last extraction run merged.
    pub folded_at: String,
}

// ─── the shared teacher-prose selection ─────────────────────────────────────
// TS: `sendToUserText` / `userFacingTextOf` / `failedOutputCallIds` in
// `src/core/native-messages.ts:158-198`. These live here (not yet in
// `messages.rs`) because coverage is their first Rust consumer.

/// JS truthiness for fields TS reads in boolean position (`isError`):
/// `false`/null/absent/empty-string/0 are falsy, everything else
/// (including objects) is truthy. Mirrors the private helper in
/// `messages.rs`.
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

/// Read the output tool's message without changing the native call.
/// Accepts partial arguments while streaming; malformed/empty inputs
/// carry no prose. TS: `sendToUserText` (`native-messages.ts:158-165`).
pub fn send_to_user_text(block: &Value) -> Option<&str> {
    if block.get("type").and_then(Value::as_str) != Some("toolCall")
        || block.get("name").and_then(Value::as_str) != Some(SEND_TO_USER_TOOL)
    {
        return None;
    }
    let message = block.get("arguments")?.get("message")?.as_str()?;
    if trim_js(message).is_empty() {
        None
    } else {
        Some(message)
    }
}

/// Learner-facing prose, in content order. Only the explicit output
/// tool joins ordinary text — thinking and all other tool inputs stay
/// out. TS: `userFacingTextOf` (`native-messages.ts:170-181`).
///
/// `content` is the message's `content` field (`None` mirrors TS
/// `undefined`): a string yields `[content]` when its JS trim is
/// non-empty (the untrimmed original is returned, as in TS); an array
/// iterates blocks, dropping failed output calls and any block whose
/// text is not a non-blank string.
pub fn user_facing_text_of(
    content: Option<&Value>,
    failed_output_calls: Option<&HashSet<String>>,
) -> Vec<String> {
    match content {
        Some(Value::String(s)) => {
            if trim_js(s).is_empty() {
                Vec::new()
            } else {
                vec![s.clone()]
            }
        }
        Some(Value::Array(blocks)) => {
            let mut out = Vec::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) == Some("toolCall")
                    && failed_output_calls.is_some_and(|failed| {
                        block
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| failed.contains(id))
                    })
                {
                    continue;
                }
                let text = if block.get("type").and_then(Value::as_str) == Some("text") {
                    block.get("text").and_then(Value::as_str)
                } else {
                    send_to_user_text(block)
                };
                if let Some(text) = text {
                    if !trim_js(text).is_empty() {
                        out.push(text.to_string());
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Failed output calls remain retry context, not delivered teaching:
/// a `send_to_user` call whose result `isError`, plus every
/// `send_to_user` call of an assistant generation whose `stopReason`
/// is `error` or `aborted` (which never executed its calls). Only
/// `toolCall` blocks are dropped; a `text` block in such a message
/// still counts. TS: `failedOutputCallIds` (`native-messages.ts:186-198`).
///
/// Divergence (malformed records only): TS can add `undefined` to the
/// set for id-less calls/results, which then matches id-less blocks.
/// Real Pi records always carry string ids; id-less entries are simply
/// not recorded here.
pub fn failed_output_call_ids(messages: &[Value]) -> HashSet<String> {
    let mut failed = HashSet::new();
    for message in messages {
        match messages::role(message) {
            "toolResult"
                if message.get("toolName").and_then(Value::as_str) == Some(SEND_TO_USER_TOOL)
                    && js_truthy(message.get("isError")) =>
            {
                if let Some(call_id) = message.get("toolCallId").and_then(Value::as_str) {
                    failed.insert(call_id.to_string());
                }
            }
            "assistant"
                if matches!(
                    message.get("stopReason").and_then(Value::as_str),
                    Some("error" | "aborted")
                ) =>
            {
                if let Some(blocks) = message.get("content").and_then(Value::as_array) {
                    for block in blocks {
                        if block.get("type").and_then(Value::as_str) == Some("toolCall")
                            && block.get("name").and_then(Value::as_str) == Some(SEND_TO_USER_TOOL)
                        {
                            if let Some(call_id) = block.get("id").and_then(Value::as_str) {
                                failed.insert(call_id.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    failed
}

// ─── view lines, tokens, fingerprint ────────────────────────────────────────

/// The extraction-relevant lines of ONE native message — the shared
/// seam between the extractor's prompt and the fingerprint. TEACHER
/// PROSE ONLY: an assistant message yields one
/// `TEACHER [<mid>] <text.trim()>` line per learner-facing prose
/// block; everything else yields NOTHING. `mid` is part of the hash
/// input, so the same prose in two messages is two slots.
/// TS: `messageViewLines` (`coverage.ts:38-49`), defaulting
/// `failed_output_calls` to `failedOutputCallIds([message])`.
pub fn message_view_lines(
    message: &Value,
    mid: &str,
    failed_output_calls: Option<&HashSet<String>>,
) -> Vec<String> {
    if messages::role(message) != "assistant" {
        return Vec::new();
    }
    let owned;
    let failed = match failed_output_calls {
        Some(failed) => failed,
        None => {
            owned = failed_output_call_ids(std::slice::from_ref(message));
            &owned
        }
    };
    user_facing_text_of(message.get("content"), Some(failed))
        .iter()
        .map(|text| format!("TEACHER [{mid}] {}", trim_js(text)))
        .collect()
}

/// The teacher's prose blocks of a transcript, in order — the
/// extractor's prompt material. SAME selection as `message_view_lines`
/// (the parity doctrine survives in this one pair), rendered without
/// the provenance prefix: plain trimmed paragraphs.
/// TS: `teacherProseBlocks` (`coverage.ts:57-65`).
pub fn teacher_prose_blocks(messages: &[Value]) -> Vec<String> {
    let failed = failed_output_call_ids(messages);
    let mut out = Vec::new();
    for message in messages {
        if messages::role(message) != "assistant" {
            continue;
        }
        for text in user_facing_text_of(message.get("content"), Some(&failed)) {
            out.push(trim_js(&text).to_string());
        }
    }
    out
}

/// Tokens of a message's view — chars/4, ceil, the app-wide estimate.
/// JS `.length` is UTF-16 code units of `lines.join("\n")` (prefixes
/// and join newlines count); empty lines → 0.
/// TS: `viewTokens` (`coverage.ts:68-70`).
pub fn view_tokens(lines: &[String]) -> u64 {
    if lines.is_empty() {
        return 0;
    }
    // utf16_len is additive over concatenation, so this equals
    // utf16_len(&lines.join("\n")) without allocating the join.
    let joined: usize = lines.iter().map(|l| utf16_len(l)).sum::<usize>() + (lines.len() - 1);
    (joined as u64).div_ceil(4)
}

/// The message-id tag as JS `${mid}` would render it: a string id
/// verbatim, missing → `"undefined"`, null/bool/number via their JS
/// spellings. Object/array ids cannot occur in typed records; they
/// fall back to the JSON mirror (JS would print `[object Object]` /
/// a comma-joined array — unreachable divergence).
fn mid_of(message: &Value) -> String {
    match message.get("id") {
        None => "undefined".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => js_stringify_value(other),
    }
}

/// Append `s` to `out` exactly as ECMA `JSON.stringify` spells a
/// string: `"` and `\` escaped, `\b \f \n \r \t` shortcuts, other C0
/// controls as `\u00xx` (lowercase hex), everything else raw UTF-8.
fn js_escape_string_into(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let n = c as u32;
                out.push_str("\\u00");
                out.push(HEX[(n >> 4) as usize] as char);
                out.push(HEX[(n & 0xf) as usize] as char);
            }
            c => out.push(c),
        }
    }
}

/// A small ECMA `JSON.stringify` mirror over a JSON value. Used only
/// for the role slot of the fingerprint input (a string or null in
/// every real record); numbers delegate to `serde_json`'s spelling.
fn js_stringify_value(v: &Value) -> String {
    let mut out = String::new();
    js_stringify_into(&mut out, v);
    out
}

fn js_stringify_into(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            out.push('"');
            js_escape_string_into(out, s);
            out.push('"');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                js_stringify_into(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, value)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('"');
                js_escape_string_into(out, key);
                out.push_str("\":");
                js_stringify_into(out, value);
            }
            out.push('}');
        }
    }
}

/// The exact string hashed for a fingerprint:
/// `JSON.stringify([role, viewLines])` — no spaces; a missing role
/// serializes as `null`. TS: `coverage.ts:79`.
fn fingerprint_input(message: &Value, view_lines: &[String]) -> String {
    let mut out = String::from("[");
    match message.get("role") {
        Some(role) => js_stringify_into(&mut out, role),
        None => out.push_str("null"),
    }
    out.push_str(",[");
    for (i, line) in view_lines.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        js_escape_string_into(&mut out, line);
        out.push('"');
    }
    out.push_str("]]");
    out
}

/// A message's coverage fingerprint: lowercase hex sha256 of role +
/// its view lines (the teacher prose, with the message id as the
/// tag). Changes exactly when the teacher prose of the message
/// changes — nothing else can re-open it.
/// TS: `messageFingerprint` (`coverage.ts:77-81`).
pub fn message_fingerprint(
    message: &Value,
    failed_output_calls: Option<&HashSet<String>>,
) -> String {
    let lines = message_view_lines(message, &mid_of(message), failed_output_calls);
    sha256_hex(fingerprint_input(message, &lines).as_bytes())
}

// ─── slots and the derived coverage state ───────────────────────────────────

/// One message's coverage-relevant projection.
/// TS: `CoverageSlot` (`coverage.ts:84-88`); `message` is cloned
/// (TS holds the reference) so slots can outlive a borrow of the
/// transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageSlot {
    pub message: Value,
    pub fp: String,
    pub tokens: u64,
}

/// Fingerprint a whole transcript, in order (used by the trigger,
/// the run, and the coverage view — one derivation everywhere).
/// TS: `coverageSlots` (`coverage.ts:92-99`) — note TS computes each
/// message's view lines twice (inside the fingerprint, then for
/// tokens); mirrored here pending profiling.
pub fn coverage_slots(messages: &[Value]) -> Vec<CoverageSlot> {
    let failed = failed_output_call_ids(messages);
    messages
        .iter()
        .map(|message| {
            let fp = message_fingerprint(message, Some(&failed));
            let tokens = view_tokens(&message_view_lines(
                message,
                &mid_of(message),
                Some(&failed),
            ));
            CoverageSlot {
                message: message.clone(),
                fp,
                tokens,
            }
        })
        .collect()
}

/// The covered-fingerprint set for one chat, from the ledger.
/// TS: `coveredSet` (`coverage.ts:102-106`).
pub fn covered_set(entries: &[CoverageEntry], chat_id: &str) -> HashSet<String> {
    entries
        .iter()
        .filter(|e| e.chat_id == chat_id)
        .map(|e| e.fp.clone())
        .collect()
}

/// The derived state of `coverageOf`: which slots are uncovered
/// (INDEXES into `slots`), plus the token totals. Messages with no
/// view lines are invisible entirely — neither covered nor uncovered.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageOf {
    pub slots: Vec<CoverageSlot>,
    pub uncovered: Vec<usize>,
    pub covered_tokens: u64,
    pub uncovered_tokens: u64,
    pub covered_count: usize,
    pub uncovered_count: usize,
}

/// Diff the transcript's fingerprints against the ledger. Every
/// `tokens === 0` slot is skipped even if its fingerprint is in the
/// ledger (`coverage.ts:134`).
/// TS: `coverageOf` (`coverage.ts:115-150`).
pub fn coverage_of(messages: &[Value], entries: &[CoverageEntry], chat_id: &str) -> CoverageOf {
    let covered = covered_set(entries, chat_id);
    let slots = coverage_slots(messages);
    let mut uncovered = Vec::new();
    let (mut covered_tokens, mut uncovered_tokens) = (0u64, 0u64);
    for (i, slot) in slots.iter().enumerate() {
        if slot.tokens == 0 {
            continue; // invisible (including failed output calls)
        }
        if covered.contains(&slot.fp) {
            covered_tokens += slot.tokens;
        } else {
            uncovered.push(i);
            uncovered_tokens += slot.tokens;
        }
    }
    let visible_count = slots.iter().filter(|s| s.tokens > 0).count();
    CoverageOf {
        uncovered_count: uncovered.len(),
        covered_count: visible_count - uncovered.len(),
        slots,
        uncovered,
        covered_tokens,
        uncovered_tokens,
    }
}

/// Batch the uncovered teacher-prose messages into token-budgeted
/// RUNS: consecutive slots, oldest first, greedy fill — a message is
/// never split. Flush before a slot only when the run is non-empty
/// and `currentTokens + slot.tokens > budget` (strictly greater — an
/// exact fit stays). A single message larger than the budget becomes
/// its own (over-budget) run. Budget `0` (TS `<= 0`; settings floor
/// the budget to a positive integer, spec 04 §2.3, so fractional/
/// negative budgets are unreachable) or no uncovered → no runs.
/// TS: `batchRuns` (`coverage.ts:159-177`). Runs are ephemeral — the
/// durable record is per-message coverage, checkpointed after each
/// run merges. Indexes into `slots` must be in bounds, as in TS
/// (`slots[i]!`).
pub fn batch_runs(
    slots: &[CoverageSlot],
    uncovered: &[usize],
    budget: u64,
) -> Vec<Vec<CoverageSlot>> {
    if budget == 0 || uncovered.is_empty() {
        return Vec::new();
    }
    let mut runs = Vec::new();
    let mut current: Vec<CoverageSlot> = Vec::new();
    let mut current_tokens: u64 = 0;
    for &i in uncovered {
        let slot = &slots[i];
        if !current.is_empty() && current_tokens + slot.tokens > budget {
            runs.push(std::mem::take(&mut current));
            current_tokens = 0;
        }
        current.push(slot.clone());
        current_tokens += slot.tokens;
    }
    if !current.is_empty() {
        runs.push(current);
    }
    runs
}

/// A batch's deterministic tag: first 12 hex of sha256 over the
/// concatenated member fingerprints (TS updates the hash once per
/// member; concatenation is the same byte stream). Re-running the
/// SAME batch produces the same tag; a re-opened (mutated) message
/// changes it. TS: `batchTag` (`coverage.ts:188-192`).
pub fn batch_tag(batch: &[CoverageSlot]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for slot in batch {
        hasher.update(slot.fp.as_bytes());
    }
    hex_encode(&hasher.finalize())[..12].to_string()
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

// ─── tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn teacher(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "assistant", "content": [{"type": "text", "text": text}]})
    }

    fn user(id: &str, text: &str) -> Value {
        json!({"id": id, "role": "user", "content": text, "timestamp": 1})
    }

    fn assistant_with_calls(id: &str, calls: &[(&str, &str, Value)]) -> Value {
        json!({
            "id": id, "role": "assistant",
            "content": calls.iter().map(|(call_id, name, args)| json!({
                "type": "toolCall", "id": call_id, "name": name, "arguments": args
            })).collect::<Vec<_>>()
        })
    }

    fn result(id: &str, call_id: &str, name: &str, is_error: bool) -> Value {
        json!({
            "id": id, "role": "toolResult", "toolCallId": call_id, "toolName": name,
            "content": [{"type": "text", "text": "x"}], "details": null,
            "isError": is_error, "timestamp": 1
        })
    }

    fn entry(chat_id: &str, fp: &str) -> CoverageEntry {
        CoverageEntry {
            chat_id: chat_id.to_string(),
            fp: fp.to_string(),
            tokens: 1,
            folded_at: "2026-09-15T00:00:00.000Z".to_string(),
        }
    }

    fn slot<'a>(slots: &'a [CoverageSlot], id: &str) -> &'a CoverageSlot {
        slots
            .iter()
            .find(|s| s.message.get("id") == Some(&json!(id)))
            .unwrap_or_else(|| panic!("slot {id}"))
    }

    fn ids<'a>(runs: &'a [Vec<CoverageSlot>]) -> Vec<Vec<&'a str>> {
        runs.iter()
            .map(|run| {
                run.iter()
                    .map(|s| s.message["id"].as_str().unwrap())
                    .collect()
            })
            .collect()
    }

    // parity: learnharness/src/core/coverage.ts:77-81 — spec 04 §2.1 (R1).
    // Expected digests produced by Node's createHash("sha256") over
    // Node's JSON.stringify([role, viewLines]) for these exact shapes.
    #[test]
    fn fingerprint_vectors_pin_ts_bytes() {
        // (message, expected fp, expected tokens)
        let cases: Vec<(Value, &str, u64)> = vec![
            (
                teacher("m1", "hello world"),
                "2ef653a2b759e322b5a6715253245ad97bc6a8fe2ba67639a52a990d66275bae",
                6,
            ),
            // legacy prose keeps its pre-send_to_user fingerprint
            // (send-to-user.test.ts:221-223)
            (
                teacher("legacy", "Old text."),
                "6963bc2375c4214b7d910c2a98fd14445d5a58d7eb2b19406fc470c2ddbf792b",
                7,
            ),
            (
                teacher("m1", "say \"hi\" \\ path"),
                "edafa52f4f9ba9c09f0e77bc6e59483a783fa3cebe1b9e84961d8b26c4e61b3d",
                7,
            ),
            (
                teacher("m1", "a\tb\nc\rd\u{1}e\u{1f}f\u{8}g\u{c}h"),
                "6d43b09c9bc880c49ed716029fa936ab9964a55a17c5fd69db767f6a0fbef20a",
                7,
            ),
            (
                teacher("m1", "emoji 💡 plus 👨‍👩‍👧‍👦 zwj"),
                "7526482744ef9abca401a3f23018e052a8823fd3d228a4ff7b09225ab788a1f3",
                11,
            ),
            (
                teacher("m1", "中文日本語 e\u{301} cafe\u{301}"),
                "4fe8931bb7926a3700dbcf754d608ff0173ce9b93541df6a80c336dc314428dd",
                7,
            ),
            // DEL and U+2028/U+2029 are emitted raw by JSON.stringify.
            (
                teacher("m1", "a\u{7f}b\u{2028}c\u{2029}d"),
                "c3611463b2412659552081df58ebc28c557ab53875d34144eee1850dff134fc6",
                5,
            ),
            // JS trim removes U+FEFF/NBSP/ideographic space at the edges.
            (
                teacher("m1", "\u{FEFF}\u{A0}padded\u{3000}\u{FEFF}"),
                "b440f470f3cd548b8296678e6fad1e89a4f971e2cbbf393718a236966a5b6a59",
                5,
            ),
            // JS trim does NOT remove U+0085 (Rust str::trim would).
            (
                teacher("m1", "\u{85}nel-start"),
                "a23f85947071ee7e986d81f26f77317d559aad41f3d25d142913a155cfd10c0c",
                6,
            ),
            // Whitespace-only and BOM-only blocks select nothing.
            (
                teacher("m1", "  \n\t "),
                "e4c3fbe50b31b82530376b9c853dddd486ebe25ccf1fb4487e0cf7c2bb5e3d10",
                0,
            ),
            (
                teacher("m1", "\u{FEFF}"),
                "e4c3fbe50b31b82530376b9c853dddd486ebe25ccf1fb4487e0cf7c2bb5e3d10",
                0,
            ),
            // Role participates even with no view lines.
            (
                user("m1", "hello world"),
                "3084ab9589db83c1f078167283d1dfb781f64bb6a05146fc719a13f8a87ca9d7",
                0,
            ),
            // A missing role serializes as null.
            (
                json!({"id": "mX", "content": [{"type": "text", "text": "hi"}]}),
                "97294f05c3603881a6466e787eb8726dde04588d242bea02914b0f0a8e12bdb2",
                0,
            ),
            // String content counts as one prose block.
            (
                json!({"id": "mS", "role": "assistant", "content": "string content here"}),
                "f49663ad610c2efd63789f04d886a7dd7b87ffe08eb8ce1579c72ef925c401ea",
                8,
            ),
        ];
        for (message, expected_fp, expected_tokens) in &cases {
            assert_eq!(
                message_fingerprint(message, None),
                *expected_fp,
                "fp for {message}"
            );
            let slots = coverage_slots(std::slice::from_ref(message));
            assert_eq!(
                slots[0].tokens, *expected_tokens,
                "tokens for {expected_fp}"
            );
            assert_eq!(slots[0].fp, *expected_fp);
        }
        // Mixed blocks: text + send_to_user + thinking + text, trimmed.
        let mixed = json!({
            "id": "m9", "role": "assistant",
            "content": [
                {"type": "text", "text": "  first  "},
                {"type": "toolCall", "id": "s1", "name": "send_to_user", "arguments": {"message": "  second  "}},
                {"type": "thinking", "thinking": "hidden"},
                {"type": "text", "text": "third"}
            ]
        });
        assert_eq!(
            message_view_lines(&mixed, "m9", None),
            [
                "TEACHER [m9] first",
                "TEACHER [m9] second",
                "TEACHER [m9] third"
            ]
        );
        assert_eq!(
            message_fingerprint(&mixed, None),
            "52025778e1b9ccac1cd5f0966118b14e332fc0c453d74d60fd2aa02997f45843"
        );
        assert_eq!(coverage_slots(std::slice::from_ref(&mixed))[0].tokens, 15);
    }

    // FIPS 180-4 known-answer vectors for the in-crate SHA-256.
    #[test]
    fn sha256_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"The quick brown fox jumps over the lazy dog"),
            "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 55]),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 56]),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 64]),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        // Streaming in odd chunks digests identically (batchTag updates
        // once per member fingerprint).
        {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            for chunk in [
                b"ab".as_slice(),
                b"cdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".as_slice(),
            ] {
                hasher.update(chunk);
            }
            assert_eq!(
                hex_encode(&hasher.finalize()),
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
            );
        }
    }

    // parity: learnharness/tests/coverage.test.ts:62-81
    #[test]
    fn fingerprint_changes_with_text_role_and_id() {
        let a = message_fingerprint(&teacher("m1", "hello world"), None);
        let b = message_fingerprint(&teacher("m1", "hello worlds"), None);
        let same = message_fingerprint(&teacher("m1", "hello world"), None);
        assert_ne!(a, b);
        assert_eq!(a, same);
        // Role is hashed too — learner prose has no view lines at all.
        assert_ne!(a, message_fingerprint(&user("m1", "hello world"), None));
        // The message id is the provenance tag: same prose, another id,
        // another fingerprint.
        assert_ne!(
            message_fingerprint(&teacher("m1", "same"), None),
            message_fingerprint(&teacher("m2", "same"), None)
        );
        assert_eq!(
            message_fingerprint(&teacher("m1", "same"), None),
            message_fingerprint(&teacher("m1", "same"), None)
        );
    }

    // parity: learnharness/tests/coverage.test.ts:83-103
    #[test]
    fn marker_messages_are_invisible() {
        let marker = json!({
            "id": "pb1", "role": "custom", "customType": "plan-block",
            "content": "", "display": true,
            "details": {"planCallId": "call_p1", "kind": "full"},
            "timestamp": 1
        });
        assert!(message_view_lines(&marker, "pb1", None).is_empty());
        let before = message_fingerprint(&teacher("t1", "the chain rule"), None);
        let slots = coverage_slots(&[teacher("t1", "the chain rule"), marker]);
        assert_eq!(
            slots[0].fp, before,
            "the neighbour's fingerprint is untouched"
        );
        assert_eq!(slots[1].tokens, 0);
    }

    // parity: learnharness/tests/coverage.test.ts:105-125
    #[test]
    fn quiz_learner_and_tool_results_are_invisible() {
        let asking = assistant_with_calls("a1", &[("q1", "quiz", json!({"question": "Q?"}))]);
        let answer = result("r1", "q1", "quiz", false);
        assert!(message_view_lines(&asking, "a1", None).is_empty());
        assert!(message_view_lines(&answer, "r1", None).is_empty());
        let slots = coverage_slots(&[asking, answer]);
        assert_eq!(slot(&slots, "a1").tokens, 0);
        assert_eq!(slot(&slots, "r1").tokens, 0);

        assert!(message_view_lines(&user("u1", "teach me"), "u1", None).is_empty());
        let demo = result("r1", "j1", "demo", false);
        assert!(message_view_lines(&demo, "r1", None).is_empty());
        let failed = result("r9", "j2", "visual", true);
        assert!(message_view_lines(&failed, "r9", None).is_empty());
    }

    // parity: learnharness/tests/coverage.test.ts:127-135
    #[test]
    fn teacher_prose_blocks_are_plain_trimmed_and_in_order() {
        let blocks = teacher_prose_blocks(&[
            user("u1", "learner asks"),
            teacher("t1", " first insight "),
            assistant_with_calls("a1", &[("q1", "quiz", json!({}))]),
            teacher("t2", "second insight"),
        ]);
        assert_eq!(blocks, ["first insight", "second insight"]);
    }

    // parity: learnharness/tests/coverage.test.ts:139-157
    #[test]
    fn coverage_of_diffs_fingerprints_against_the_ledger() {
        let messages = vec![
            teacher("m1", "aaaa"),
            teacher("m2", "bbbb"),
            teacher("m3", "cccc"),
        ];
        let slots = coverage_slots(&messages);
        let entries = vec![
            entry("c1", &slot(&slots, "m1").fp),
            entry("c1", &slot(&slots, "m2").fp),
            // Another chat's entries are irrelevant to c1's coverage.
            entry("c2", &slot(&slots, "m3").fp),
        ];
        let cov = coverage_of(&messages, &entries, "c1");
        // `uncovered` is INDEXES (the batcher batches by position).
        assert_eq!(cov.uncovered, [2]);
        assert_eq!(cov.slots[cov.uncovered[0]].message["id"], "m3");
        assert_eq!(cov.covered_count, 2);
        assert_eq!(cov.uncovered_count, 1);
        assert_eq!(cov.uncovered_tokens, slot(&slots, "m3").tokens);
        assert_eq!(
            cov.covered_tokens,
            slot(&slots, "m1").tokens + slot(&slots, "m2").tokens
        );
    }

    // parity: learnharness/tests/coverage.test.ts:159-172
    #[test]
    fn mutated_covered_message_reopens_only_itself() {
        let messages = vec![teacher("m1", "aaaa"), teacher("m2", "bbbb")];
        let entries: Vec<CoverageEntry> = coverage_slots(&messages)
            .iter()
            .map(|s| entry("c1", &s.fp))
            .collect();
        assert_eq!(coverage_of(&messages, &entries, "c1").uncovered_count, 0);
        let mutated = vec![teacher("m1", "aaaa!"), messages[1].clone()];
        let cov = coverage_of(&mutated, &entries, "c1");
        assert_eq!(cov.uncovered, [0]);
        assert_eq!(cov.slots[0].message["id"], "m1");
    }

    // parity: learnharness/tests/coverage.test.ts:176-223
    #[test]
    fn batch_runs_greedy_oldest_first_never_splits() {
        // Each view line is 53 UTF-16 units → 14 tokens; budget 45 fits
        // three, the fourth overflows.
        let slots = coverage_slots(&[
            teacher("m1", &"a".repeat(40)),
            teacher("m2", &"b".repeat(40)),
            teacher("m3", &"c".repeat(40)),
            teacher("m4", &"d".repeat(40)),
        ]);
        assert!(slots.iter().all(|s| s.tokens == 14));
        assert_eq!(
            ids(&batch_runs(&slots, &[0, 1, 2, 3], 45)),
            vec![vec!["m1", "m2", "m3"], vec!["m4"]]
        );
        // An exact fit stays (flush only when strictly over budget).
        assert_eq!(
            ids(&batch_runs(&slots[..3], &[0, 1, 2], 42)),
            vec![vec!["m1", "m2", "m3"]]
        );
        // A single message larger than the budget rides alone.
        let big = coverage_slots(&[
            teacher("m1", &"x".repeat(400)),
            teacher("m2", &"y".repeat(20)),
        ]);
        assert_eq!(
            ids(&batch_runs(&big, &[0, 1], 10)),
            vec![vec!["m1"], vec!["m2"]]
        );
        // Zero budget / nothing uncovered → no runs.
        assert!(batch_runs(&coverage_slots(&[teacher("m1", "hi")]), &[0], 0).is_empty());
        assert!(batch_runs(&[], &[], 4096).is_empty());
        // Learner messages and tool results never join a batch.
        let messages = vec![
            user("u1", "learner asks"),
            teacher("t1", &"x".repeat(40)),
            result("r1", "q1", "quiz", false),
            teacher("t2", &"y".repeat(40)),
        ];
        let cov = coverage_of(&messages, &[], "c1");
        assert_eq!(cov.uncovered, [1, 3]);
        assert_eq!(
            ids(&batch_runs(&cov.slots, &cov.uncovered, 15)),
            vec![vec!["t1"], vec!["t2"]]
        );
    }

    // parity: learnharness/tests/coverage.test.ts:227-238
    #[test]
    fn batch_tag_is_deterministic_ordered_and_mutation_sensitive() {
        let slots = coverage_slots(&[teacher("m1", "aaaa"), teacher("m2", "bbbb")]);
        // Pinned via Node createHash over the member fingerprints.
        assert_eq!(batch_tag(&slots), "9109bcefe075");
        assert_eq!(
            batch_tag(&slots),
            batch_tag(&coverage_slots(&[
                teacher("m1", "aaaa"),
                teacher("m2", "bbbb")
            ]))
        );
        let mut reversed = slots.clone();
        reversed.reverse();
        assert_ne!(batch_tag(&slots), batch_tag(&reversed));
        let mutated = coverage_slots(&[teacher("m1", "aaaa!"), teacher("m2", "bbbb")]);
        assert_ne!(batch_tag(&slots), batch_tag(&mutated));
    }

    // parity: learnharness/tests/send-to-user.test.ts:155-162
    #[test]
    fn send_to_user_text_extracts_only_nonblank_output_messages() {
        let kept = "  **Keep spacing and math** $x$\n";
        let call = |name: &str, message: Value| json!({"type": "toolCall", "id": "send-1", "name": name, "arguments": {"message": message}});
        assert_eq!(
            send_to_user_text(&call("send_to_user", json!(kept))),
            Some(kept)
        );
        for block in [
            Value::Null,
            json!({}),
            json!({"type": "text", "text": "ordinary"}),
            call("send_to_user", json!(2)),
            call("send_to_user", json!("  ")),
            call("other", json!("An explanation.")),
        ] {
            assert_eq!(send_to_user_text(&block), None, "{block}");
        }
        let blocks = vec![
            Value::Null,
            json!({"type": "thinking", "thinking": "Not lesson prose."}),
            json!({"type": "text", "text": "First"}),
            call("send_to_user", json!(kept)),
            json!({"type": "toolCall", "id": "q1", "name": "quiz", "arguments": {"question": "Q?"}}),
        ];
        assert_eq!(
            user_facing_text_of(Some(&json!(blocks)), None),
            ["First", kept]
        );
    }

    fn output_call(id: &str, message: &str) -> Value {
        json!({"type": "toolCall", "id": id, "name": SEND_TO_USER_TOOL, "arguments": {"message": message}})
    }

    fn output_ack(id: &str, call_id: &str, is_error: bool) -> Value {
        json!({
            "id": id, "role": "toolResult", "toolCallId": call_id,
            "toolName": SEND_TO_USER_TOOL,
            "content": [{"type": "text", "text": "ack"}],
            "details": null, "isError": is_error, "timestamp": 1
        })
    }

    // parity: learnharness/tests/send-to-user.test.ts:211-224
    #[test]
    fn send_to_user_prose_is_selected_once_in_order() {
        let message = json!({
            "id": "a1", "role": "assistant",
            "content": [
                {"type": "text", "text": "First."},
                output_call("send-1", "Second."),
                {"type": "thinking", "thinking": "Hidden."},
                output_call("send-2", "Third.")
            ]
        });
        let messages = vec![
            message.clone(),
            output_ack("result-send-1", "send-1", false),
            output_ack("result-send-2", "send-2", false),
        ];
        assert_eq!(
            message_view_lines(&message, "a1", None),
            [
                "TEACHER [a1] First.",
                "TEACHER [a1] Second.",
                "TEACHER [a1] Third."
            ]
        );
        assert_eq!(
            teacher_prose_blocks(&messages),
            ["First.", "Second.", "Third."]
        );
        assert_eq!(coverage_of(&messages, &[], "fixture").uncovered_count, 1);
    }

    // parity: learnharness/tests/send-to-user.test.ts:226-253
    #[test]
    fn failed_output_calls_never_become_delivered_teaching() {
        let with_text = json!({
            "id": "a1", "role": "assistant",
            "content": [
                {"type": "text", "text": "Keep this."},
                output_call("send-1", "Do not treat this as delivered.")
            ]
        });
        let messages = vec![with_text, output_ack("result-send-1", "send-1", true)];
        assert_eq!(teacher_prose_blocks(&messages), ["Keep this."]);
        // Only-output + error ack: nothing uncovered, zero tokens.
        let only_output = json!({
            "id": "a1", "role": "assistant",
            "content": [output_call("send-1", "An explanation.")]
        });
        let cov = coverage_of(
            &[
                only_output.clone(),
                output_ack("result-send-1", "send-1", true),
            ],
            &[],
            "fixture",
        );
        assert_eq!(cov.uncovered_count, 0);
        assert_eq!(cov.uncovered_tokens, 0);
        // Truncated generations (error/aborted, no result at all) drop
        // the output call; ordinary text survives.
        for stop in ["error", "aborted"] {
            let mut interrupted = only_output.clone();
            interrupted["content"] = json!([
                {"type": "text", "text": "Keep ordinary text."},
                output_call("send-1", "Unfinished output.")
            ]);
            interrupted["stopReason"] = json!(stop);
            assert_eq!(
                message_view_lines(&interrupted, "a1", None),
                ["TEACHER [a1] Keep ordinary text."],
                "{stop}"
            );
            let mut lonely = only_output.clone();
            lonely["stopReason"] = json!(stop);
            let cov = coverage_of(std::slice::from_ref(&lonely), &[], "fixture");
            assert_eq!(cov.uncovered_count, 0, "{stop}");
        }
    }

    // parity: learnharness/src/core/coverage.ts:68-70 (viewTokens)
    #[test]
    fn view_tokens_counts_utf16_units_of_the_joined_lines() {
        assert_eq!(view_tokens(&[]), 0);
        assert_eq!(view_tokens(&["".to_string()]), 0);
        // "ab\ncd" is 5 units → ceil(5/4) = 2 (the join newline counts).
        assert_eq!(view_tokens(&["ab".to_string(), "cd".to_string()]), 2);
        // UTF-16, not scalar count: 3 astral chars = 6 units → 2 tokens.
        assert_eq!(view_tokens(&["💡💡💡".to_string()]), 2);
    }

    // parity: spec 04 §2.1 + R1; TS values produced by coverage.ts
    // itself over the golden records (Node, verbatim functions).
    // The fixture ledger (graph/coverage.jsonl) carries rows only for
    // five OTHER chats, so for both golden chats the ledger diff is
    // the empty-graph diff: zero covered.
    #[test]
    fn golden_chats_match_ts_coverage_exactly() {
        let ledger: Vec<CoverageEntry> =
            include_str!("../../../learnharness/tests/fixtures/golden-data/graph/coverage.jsonl")
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str(l).expect("coverage row parses"))
                .collect();
        assert_eq!(ledger.len(), 105);

        let teach: Value = serde_json::from_str(include_str!(
            "../../../learnharness/tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json"
        ))
        .expect("golden teach chat parses");
        let messages = teach["messages"].as_array().expect("messages array");
        let chat_id = teach["id"].as_str().unwrap();
        assert_eq!(chat_id, "chat_mv27rrra_feff23b6");
        // The fixture ledger has no rows for this chat.
        assert!(covered_set(&ledger, chat_id).is_empty());
        for entries in [&[][..], &ledger[..]] {
            let cov = coverage_of(messages, entries, chat_id);
            assert_eq!(cov.slots.len(), 95);
            assert_eq!(cov.uncovered_count, 32);
            assert_eq!(cov.uncovered_tokens, 6257);
            assert_eq!(cov.covered_count, 0);
            assert_eq!(cov.covered_tokens, 0);
            let visible: Vec<&CoverageSlot> = cov.slots.iter().filter(|s| s.tokens > 0).collect();
            assert_eq!(visible.len(), 32);
            assert_eq!(message_id_of(visible[0]), "msg_mv27s2zx_48e5ff75");
            assert_eq!(
                visible[0].fp,
                "ddb2336886dc14225396ae4df3a4a26bbc2f46146ccc5a8b24b79772635fa933"
            );
            assert_eq!(visible[0].tokens, 230);
            assert_eq!(message_id_of(visible[31]), "msg_mv28x8mq_8ecad016");
            assert_eq!(
                visible[31].fp,
                "dd0ee409c97ffebb764f4e2a80f00dd70bb68eda739625d13f59ffab22dd7474"
            );
            assert_eq!(visible[31].tokens, 237);
        }

        let practice: Value = serde_json::from_str(include_str!(
            "../../../learnharness/tests/fixtures/golden-data/chats/chat_mv293wv5_10656952.json"
        ))
        .expect("golden practice chat parses");
        let messages = practice["messages"].as_array().expect("messages array");
        let chat_id = practice["id"].as_str().unwrap();
        assert_eq!(chat_id, "chat_mv293wv5_10656952");
        assert!(covered_set(&ledger, chat_id).is_empty());
        for entries in [&[][..], &ledger[..]] {
            let cov = coverage_of(messages, entries, chat_id);
            assert_eq!(cov.slots.len(), 18);
            assert_eq!(cov.uncovered_count, 5);
            assert_eq!(cov.uncovered_tokens, 758);
            assert_eq!(cov.covered_count, 0);
            assert_eq!(cov.covered_tokens, 0);
            let visible: Vec<&CoverageSlot> = cov.slots.iter().filter(|s| s.tokens > 0).collect();
            assert_eq!(visible.len(), 5);
            assert_eq!(message_id_of(visible[0]), "msg_mv29456u_35ff510c");
            assert_eq!(
                visible[0].fp,
                "7e0a680910dba7a911794ff85b283e7b6bb7b7752b1ddd7665a6f18281a44365"
            );
            assert_eq!(visible[0].tokens, 26);
            assert_eq!(message_id_of(visible[4]), "msg_mv29bac1_4b9950a3");
            assert_eq!(
                visible[4].fp,
                "61644b2bcbfc9745ab7ef0e89b4f5ab862f49167f2a1452a88772f4a8d8f2906"
            );
            assert_eq!(visible[4].tokens, 110);
        }
    }

    fn message_id_of(slot: &CoverageSlot) -> &str {
        slot.message["id"].as_str().expect("message id")
    }
}

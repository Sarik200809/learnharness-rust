# STT3 assessment — GPUI capture textual wiring readiness

Date: 10 Dec 2026. Read-only assessment (no code edited, no builds run).
Scope: STT3 only — GPUI microphone capture feeding the already-landed
STT1/STT2 backends. STT4 (local Parakeet, sherpa-onnx) is out of scope
except where the batch path touches it.

Delegated design authority: `PORT-PLAN.md:229-237` — "STT3 GPUI capture
(cpal, linear resample first, no AEC — recorded risk)". Oracle:
`learnharness/` (read-only) is truth for behavior.

## Verdict in one paragraph

STT3 is **unblocked on the backend** and **greenfield on the GPUI side**.
`lh-server` already exposes everything capture needs: a Deepgram
streaming driver (`DeepgramSessionHandle::spawn/start/push_pcm/finish/
cancel`), a batch transcribe service (`App::transcribe_batch`), and the
pure recorder state machine + meter math + PCM helpers in `lh-core`.
`lh-app` has the inert affordance shell already rendered (the "Dictate"
stats-bar slot, mic icon included) but zero capture, zero keybinding,
zero dictation state. `cpal` is **not in the dependency tree at all**
(not even transitively) — adding it to `lh-app` is a new-dep step with
ALSA build implications on Linux. The main wiring risks are: (1) the
streaming handle must be spawned inside the Tokio runtime (the GPUI
thread has none), (2) the warm-token cache currently dies with each
session because `AppDeepgramMint` is constructed per call, and (3) the
GPUI settings summary does not expose the full dictation snapshot the
batch path needs.

---

## 1. Backend contract STT3 must feed

### 1.1 Frame format (the one hard contract)

Everything downstream expects **mono s16le PCM at 16 000 Hz**:

- `lh_core::dictation::DICTATION_SAMPLE_RATE = 16000`
  (`crates/lh-core/src/dictation.rs:96`), and the Deepgram URL pins it:
  `encoding=linear16&sample_rate=16000&channels=1`
  (`crates/lh-core/src/dictation.rs:335-340`).
- Batch: `wav_bytes(pcm)` wraps raw s16le bytes in a server-generated
  44-byte WAV header at the same rate (`dictation.rs:988-1024`); the
  service rejects empty/odd-length PCM (`crates/lh-server/src/stt.rs:831-833`)
  and caps at `DICTATION_MAX_PCM_BYTES` = 10 min × 16 kHz × 2 B =
  19 200 000 B (`dictation.rs:98-100`, enforced `stt.rs:825-830`).
- Frame size is STT3's choice, but the oracle's worklet ships
  **2048-sample (128 ms) frames** (`learnharness/public/worklets/pcm-capture.js:15,28,56-60`),
  and the driver's pre-open queue cap is counted in frames
  (`DEEPGRAM_QUEUE_CAP = 256`, `stt.rs:966`) — the "~32 s" headroom in
  spec 06 only holds at 128 ms frames. Use 2048 samples/frame.
- Float→s16le conversion already exists, worklet-exact, in
  `PcmAccumulator::push_frame` (`dictation.rs:960-967`, conversion at
  `:971-984`, currently module-private). STT3 should either export it or
  feed frames through a scratch `PcmAccumulator` and drain `buf`.
  Note its 10-minute cap semantics: `push_frame` truncates at the cap
  and returns `limit_hit()` (`dictation.rs:946-950`) — that is the
  batch `limit` event; the streaming driver has no cap (Deepgram
  endpointing governs), so the accumulator is batch-only glue.

### 1.2 Streaming lifecycle (Deepgram engine, `lh-server`)

API surface, `crates/lh-server/src/stt.rs`:

```rust
// stt.rs:1171-1201  config: language, socket, mint, queue_cap=256,
//                    close_settle=3000ms, open_timeout=10s, on_ready
pub struct DeepgramSessionConfig { ... }

// stt.rs:1214-1218  recorder-facing handle
pub struct DeepgramSessionHandle {
    cmd_tx: mpsc::UnboundedSender<DeepgramCmd>,
    result: Arc<Mutex<Option<Result<String, DictationTransportError>>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}
impl DeepgramSessionHandle {
    pub fn spawn(config: DeepgramSessionConfig) -> Self          // :1488
    pub async fn start(&self)                                     // :1526 mic-live → connect socket
    pub fn push_pcm(&self, frame: Vec<u8>)                        // :1532 sync, non-blocking send
    pub fn cancel(&self)                                          // :1538
    pub async fn finish(&mut self) -> Result<String, DictationTransportError> // :1545
}

// stt.rs:1565-1579 production entry point (language read from settings)
pub fn start_deepgram_session(app: &App) -> Result<DeepgramSessionHandle, SttError>
// App wrapper: crates/lh-server/src/app.rs:1251-1255
```

Lifecycle semantics STT3 drives (driver `stt.rs:1342-1482`):

- `spawn` kicks the warm token mint concurrently (`stt.rs:1494-1497`);
  the socket connects **only after `start()`** (`DeepgramCmd::Start`,
  `stt.rs:1303-1305`) — this is the oracle's "socket opens only when
  the mic graph is live" law (`dictation-engines.ts:70-71,136`).
  STT3 order: open capture → first frames flowing → `start()`.
- `push_pcm` before OPEN queues drop-oldest at 256 frames, flushes in
  order on open (`stt.rs:1306-1320,1415`); after `finish`/`cancel`
  frames are silently ignored (`stt.rs:1307-1309`).
- `finish`: sends `{"type":"CloseStream"}` (`stt.rs:1273-1284`),
  settles `Ok(assembled_text)` on WS close code 1000 or after the
  **3000 ms** safety deadline (`stt.rs:968,1357-1360`); if never opened
  and frames are buffered, 10 s open timeout →
  `Err("Deepgram connection timedout")` via `settle_err`
  (`stt.rs:969-975,1361-1364`); empty + never opened settles `Ok("")`
  immediately (`stt.rs:1329-1330`). `finish` is idempotent — a second
  call returns the same settled value (`stt.rs:1542-1548`).
- `cancel`: settlement is `Ok("")`, all finals discarded
  (`stt.rs:1269-1271,1536-1540`) — matches oracle `session.cancel()`
  resolving `""` (`dictation-engines.ts:150`).
- Abnormal close (≠1000) while not stopping: exactly **1** reconnect
  on a fresh token (`stt.rs:1458-1461`); second failure settles
  `Err(DictationTransportError{transcript, message})` carrying the
  finalized words (`stt.rs:1463-1464,526-532` in lh-core). Token mint
  failure at start settles `Err` with the mint's message
  (`stt.rs:1374-1377`); connect failure → `"Could not connect to
  Deepgram"` (`stt.rs:1423`); send failure → `"Deepgram connection
  lost"` (`stt.rs:1294`).
- **No interim events exist.** `interim_results=false` is pinned in the
  URL, and `FinalsAssembler` accepts only
  `type=="Results" && is_final==true`
  (`dictation.rs:474-479,493-509`). Nothing textual renders during
  recording (oracle law, spec 06:1067) — STT3b "interim" work is the
  meter and phase UI, not transcript streaming.
- The handle spawns Tokio tasks internally (`tokio::spawn`,
  `stt.rs:1494,1517`): **STT3 must create the session from inside the
  runtime** (via `BackendBridge.handle`, `runtime.rs:52-57`), never on
  the GPUI thread. `push_pcm`/`cancel` are sync and safe from a cpal
  callback thread (unbounded channel send, `stt.rs:1532-1534`), but a
  forwarder task is still cleaner (see §5).

Errors surfaced to the recorder are strings via
`DictationTransportError.message` (`dictation.rs:527-547`) plus the
keyless special case: a missing Deepgram key mints as
`"Dictation needs a Deepgram key"` (`DICTATION_KEYLESS`, `stt.rs:973`,
mapped at `stt.rs:1128-1129`) — STT3 must special-case that exact
string for the settings deep-link, as the oracle does
(`dictation.tsx:336`).

### 1.3 Recorder contract (already ported, pure)

The oracle recorder law is already a pure Rust machine in `lh-core` —
STT3 is an *executor* for its effects, not a new state machine:

- `RecorderMachine` (`dictation.rs:653-889`): phases
  `Idle|Connecting|Recording|Stopping` (`:571-572` alias `Phase`),
  generation-stamped transitions, single-owner rule
  (`ActiveElsewhere` / `"Dictation is active elsewhere"`, `:576`).
- Effects: `OpenSession{engine}`, `AppendText{dest,text}`,
  `StopSession`, `CancelSession`, `WarmToken`, `Discard`
  (`dictation.rs:597-618`). `AppendText` only on non-empty settle,
  into the destination captured at start (`:789-815`); transport
  failure still appends the carried transcript and sets `error`
  (`:822-832`); cancel bumps generation and discards (`:838-846`).
- `finish_for(dest)` — submit paths await only their own destination;
  wrong destination resolves immediately (`dictation.rs:853-883`).
- `join_dictation(current, final)` (`dictation.rs:907-913`): trim-end
  + single space; empty current yields the final untouched.
- Meter: `rms_to_meter` −50..−10 dB (`dictation.rs:578-592`);
  tick/cells constants live oracle-side (`METER_TICK_MS=60`,
  `METER_CELLS=48`, `dictation.tsx:21-22`).

### 1.4 Batch contract (non-Deepgram engines)

`App::transcribe_batch(engine_id, config_snapshot: &Value, pcm: Vec<u8>)
-> Result<String, SttError>` (`app.rs:1230-1244`, service
`stt.rs:801-928`):

- Engine must be one of openai/groq/custom/parakeet; **deepgram →
  404 `"Unknown batch dictation engine."`** (`stt.rs:808-810`).
- `config_snapshot` is the recording-time settings JSON, strictly
  validated (`parse_batch_config_snapshot`, `stt.rs:536-572`) and
  **stale-checked twice** against live settings (409
  `"Dictation settings changed during recording. Record again with the
  current settings."`, `stt.rs:580-589,814-816,834-837`). STT3 must
  capture the snapshot at record-start, not at stop.
- Errors are `SttError::Http{status,message}` with TS-exact strings
  (`stt.rs:77-81,499-502`): 503 needs-key / custom-unconfigured, 413
  over-cap, 400 invalid PCM, 502 generic failure, 504 upstream timeout
  (300 s, `stt.rs:494,892`). Parakeet today returns 502
  `"The on-device speech model is not downloaded"`
  (`stt.rs:497,746-748`) until STT4.
- HTTP twins exist (`crates/lh-http/src/routes/stt.rs:295-368`) but
  STT3 in-process calls `App` directly — no HTTP needed.

### 1.5 Known backend gap: warm token does not survive a run

`start_deepgram_session` constructs a **fresh** `AppDeepgramMint`
(every call, `stt.rs:1576`), whose `WarmMinter` cache
(`stt.rs:1113-1124`) therefore never persists across recordings. The
oracle pre-mints at mount and after each run (3 min TTL,
`dictation-engines.ts:7,41-42`). Within one session the mint still
works (concurrent kick + single-flight), so this is a latency nit,
not a blocker — but the `RecorderEffect::WarmToken` effect currently
has nothing persistent to warm. Fix options (pick in STT3b, small
`lh-server` change): store one `Arc<AppDeepgramMint>` on `App`, or
have the GPUI executor keep the mint alive. Record as a spec-06
correction either way (§6).

---

## 2. lh-app hook points: what exists at HEAD

### 2.1 The affordance exists; nothing behind it

- Stats-bar middle slot already renders the Dictate bar:
  `h_flex().id("stats-dictate-bar")…child(Icon::new(LucideIcon::Mic))`
  `.child("Dictate")` with tooltip `"Not ported yet"`
  (`crates/lh-app/src/composer.rs:385-405`). No `on_click` at all —
  unlike its neighbours (model pill opens Settings,
  `composer.rs:425-431`). This is the exact slot STT3 wires.
- There is **no dictation field, enum, or module** in `LearnHarnessApp`
  (struct at `crates/lh-app/src/app_view.rs:65-98`: `composer_input`,
  `question_draft`, `action_error`, …), no `mod dictation` in
  `main.rs:7-18`, and no mention of dictation in `runtime.rs`.
  Repo-wide `cpal|rubato|speech|rodio|audio` grep over `lh-app`
  returns only a font license file.
- Keybindings: **none exist.** No `intercept_keystrokes`, no
  `on_key_down`, no `actions!` anywhere in `lh-app/src` (grep: zero
  hits). Mod+D (`toggle-dictation`, spec 06:1240,1770) and the Esc
  fallback chain (spec 06:105,1785) are unbuilt infrastructure —
  STT3 should register a minimal scoped handler (root-div
  `on_key_down` for Mod+D + Esc-while-recording), not the full
  spec-06:1787 interceptor.

### 2.2 Where recording state would live

Spec 06:1579 prescribes an app-global `DictationService` entity:
`idle|connecting|recording|stopping` machine + destination registry +
warm token + 60 ms RMS stream, one window-wide owner. Reality check
against current structure:

- The machine half already exists as pure `lh_core::RecorderMachine`
  (§1.3) — the spec predates STT2 and double-counts it. STT3 needs an
  **executor struct** (not a GPUI `Entity` per se): it owns the
  `RecorderMachine`, the live session handle / PCM accumulator, the
  capture stream, and the meter ring.
- Natural home: a field on `LearnHarnessApp`
  (`app_view.rs:65-98`) — the app is already the single root view
  owning `composer_input`, `question_draft`, `bridge`
  (`app_view.rs:66,82-83`). A separate global entity adds
  clone-across-contexts plumbing for one window-wide owner; keep it a
  plain field + `cx.notify()` like everything else in this file.
- Backend access pattern to copy: `BackendBridge` spawns work on the
  Tokio handle and reports back via `UiEvent`
  (`runtime.rs:187-221` send_message pattern; `UiEvent` enum
  `runtime.rs:21-48`). STT3 adds e.g.
  `UiEvent::DictationSettled(Result<String,DictationTransportError>)`
  and a `start_streaming()` bridge method that calls
  `app.start_deepgram_session()` **inside** `handle.spawn` (§1.2
  runtime requirement). `push_pcm` per frame can ride a std/tokio
  channel from the capture callback into that same spawned task, or
  be called directly (sync send) — either way the handle is created
  on-runtime.
- App lifecycle: there is no suspend/quit cleanup today.
  `ShutdownGuard` drop stops the runtime (`runtime.rs:59-69`);
  navigation (`go_home`/`select_chat`/`open_new_session`,
  `app_view.rs:471-511`) just swaps route — STT3 must add
  cancel-on-navigate/unmount semantics (oracle:
  `dictation-flow.test.tsx:469,481` unmount cases; cleanup-on-unmount
  `dictation.tsx:327`).

### 2.3 Text insertion point

Oracle insertion is **end-append, never cursor/selection**: every
target does `joinDictation(currentRefValue, text)` —
composer (`chat.tsx:972`), home topic (`home.tsx:66`), question
answer/thinking (`question-dock.tsx:499,503`), reading-thinking
(`reading-thinking.tsx:60`), practice thinking
(`practice-dock.tsx:90`), side draft (`chat.tsx:1048`). So STT3 does
not need a cursor API in gpui-component; it needs read-modify-write:

- Current value: `input.read(cx).value()` (already used everywhere,
  e.g. `composer.rs:40`, `app_view.rs:596`).
- Write: `input.set_value(joined, window, cx)` — the precedent is in
  tree (`app_view.rs:603-605` clears the composer; `:527-529` sets the
  rename field). Caveat to verify in STT3a: `set_value` whole-value
  replacement may reset caret/undo — acceptable parity-wise (oracle
  appends to the DOM value end), but check whether the pinned
  gpui-kit 0.12 `TextareaState` exposes a cursor-preserving insert;
  if not, record the caret nuance as a deviation line.
- Destinations in current lh-app, mapped:
  - `composer_input: Entity<TextareaState>` (`app_view.rs:82`) — Home
    topic, NewSession, and Chat composer all share this one entity
    (single `Textarea` render at `composer.rs:218-221`). Oracle's
    "topic field on Home" (spec 06:126) is the same field here.
  - `QuestionDraft::{thinking_input, free_text_input, other_input}`
    (`question_card.rs:38-40`) — the question-dock answer/thinking
    targets. **No reading-thinking field exists in lh-app yet** (no
    teach-check-unrevealed surface), and no practice-dock thinking
    field — those destinations arrive with their features; STT3's
    destination registry should be an enum with the composer +
    question variants live, others stubbed by feature absence.
  - Submit-must-finish-first: `submit_composer` (`app_view.rs:584-619`)
    and `submit_active_question` (`app_view.rs:707-730`) must await
    `RecorderMachine::finish_for` settlement for their destination
    before reading the input value — the oracle's
    finish-then-ref-mirror-read law (spec 06:113,1067;
    `dictation.tsx:307-316`). Today both read synchronously.

### 2.4 Settings the GPUI side can see (gap)

`SettingsSummary` exposes only `dictation_engine: Option<String>`
(`app.rs:180-183`) — no language, Groq model, or custom URL/model.
Streaming doesn't care (`start_deepgram_session` reads language
server-side, `stt.rs:1566-1572`), but **batch needs a full
`BatchConfigSnapshot` built GPUI-side at record-start**
(`stt.rs:508-514`). `lh-core` has the type (`DictationSettings`,
`settings.rs:141-152`) but `App` exposes no getter (only
`settings_record() -> Option<Value>`, `app.rs:1568`, from which the
snapshot could be derived via `Settings::dictation()` —
`lh-core/settings.rs:597`). STT3a needs one small `lh-server`
addition: `App::dictation_settings()` (or extend the summary).
Also note `App::dictation_engine()` already exists (`app.rs:536-537`)
and the engine===None + no-deepgram-key case must refuse *before*
opening the mic (oracle: `dictation-flow.test.tsx:258`).

---

## 3. cpal reality check

- **Not in the tree.** `Cargo.lock` contains no `cpal`, `rubato`, or
  `rodio` (verified by scan); `gpui-component 0.12.0`'s locked
  dependency list has no audio crate and no speech feature enabled;
  `crates/lh-app/Cargo.toml:11-29` lists no audio dep. cpal would be a
  brand-new direct dependency of `lh-app` only — correctly confined
  (capture is a platform concern; `lh-core`/`lh-server` stay
  audio-free per the dependency law).
- Spec wording: `cpal (0.18.2)` + "linear resampler (`rubato`
  *(verify version)* or simple polyphase 16kHz mono PCM linear16)"
  (`spec/06-ui-design.md:1795`); PORT-PLAN's delegated default
  resolves the *(verify)*: **"linear resample first, no AEC —
  recorded risk"** (`PORT-PLAN.md:232-233`). Confirmed consistent.
  Plan on a hand-rolled streaming linear interpolator (~80 lines,
  carries fractional phase across callbacks) — no new resampler dep.
- GPUI itself is irrelevant to capture: gpui-kit has no audio API in
  play here. Spec explicitly rejects `gpui-component/speech`
  (`spec/06-ui-design.md:1795,1817`) — OS recognizers have the wrong
  semantics (no deferred-final control, no Nova-3 params).
- What cpal must solve in STT3a (flagged, not solved here):
  - **Device negotiation**: default input device, its native sample
    rate (48 kHz typical, 44.1 kHz possible) and format (f32/i16/u16)
    and channel count (often 2). STT3 needs: take config → downmix to
    mono (mean of channels) → linear-resample to 16 kHz → s16le via
    the worklet-exact conversion (§1.1). Prefer requesting 16 kHz
    mono from the device config when offered, fall back to native +
    resample (many devices reject non-native rates).
  - **Linux/ALSA build**: cpal on Linux needs ALSA headers/libs at
    compile time (`libasound2-dev`); CI containers and the weak dev
    box need it installed — a packaging/CI note, and a reason to keep
    cpal behind the capture module so `cargo check` of other crates
    never sees it. Runtime on this class of system is usually
    PipeWire's ALSA compat layer; cpal/ALSA bypasses the Wayland
    portal entirely (no xdg-desktop-portal mic prompt — permission
    failures surface as device-open errors instead of the browser's
    `NotAllowedError`; map open-failure → oracle's
    `"Microphone permission denied"` string, `dictation.tsx:300-302`).
  - No AEC/noise-suppression/AGC: browser constraints
    `{channelCount:1, echoCancellation, noiseSuppression,
    autoGainControl}` (`dictation.tsx:272`) have no cpal equivalent —
    recorded risk, accepted by delegated default; Deepgram-side
    handling may differ audibly (spec 06:1895-1898,2223).
  - Exclusive-ish device access: one stream at a time aligns with the
    one-owner recorder law; device unplug / PipeWire suspend /
    suspend-resume are unhandled edges to log, not solve, in STT3a.

---

## 4. Batch path as STT3.0 fallback

Usable, with one honest caveat. `App::transcribe_batch` +
`PcmAccumulator` (§1.4, §1.1) give a complete record→stop→transcribe→
insert loop with zero streaming complexity, and the service is fully
tested (`crates/lh-server/tests/stt_batch.rs`). Caveat: **batch
refuses the Deepgram engine** (`stt.rs:808-810`), and Deepgram is the
legacy default whenever its key is present and no engine is saved
(`app.rs:536-537`, `lh-core/dictation.rs:105-110`). So STT3a-batch
covers openai/groq/custom (and parakeet-as-502 until STT4), while
Deepgram-configured users — plausibly the majority — get nothing
until STT3b. Recommendation: build STT3a's capture core behind an
engine-agnostic frame sink (§5) so batch is the first sink, streaming
the second; if schedule pressure appears, swapping the order
(streaming first, since the driver already exists and covers the
default engine) costs nothing architecturally. The capture/resample/
insertion work — the actual risk — is identical either way.

---

## 5. Sequenced implementation plan

Efforts: S ≈ ≤2 days, M ≈ 3–5 days, L ≈ 1–2 weeks (one agent, weak
machine, excluding review/integration).

### Test seam first (applies to all steps)

No real mic in CI. Design the capture behind a trait in `lh-app`:

```rust
/// lodash-free, std-only seam: samples in, nothing else.
trait FrameSink: Send {
    fn push_frame(&mut self, pcm16le_16k: &[u8], rms: f32);
}
trait AudioCapture: Send {
    fn start(&mut self, sink: Box<dyn FrameSink>) -> Result<(), CaptureError>;
    fn stop(&mut self);              // flush tail frame, then join callback thread
    fn is_running(&self) -> bool;
}
```

- Production: `CpalCapture` (cpal stream on its own thread; callback
  downmixes → linear-resamples → converts → `sink.push_frame`;
  RMS computed pre-conversion over the mono f32 quantum, matching the
  worklet's level stream, `pcm-capture.js:47-50`).
- Test double: `ScriptedCapture` — replays a `Vec<(frame,rms)>` at
  test pace (or all-at-once) into the sink; `FailingCapture` for
  open-error paths. Executor logic (RecorderMachine effects, session
  lifecycle, insertion) is tested against these with a fake session
  (the `DeepgramSocket`/`DeepgramMint` fakes already exist:
  `crates/lh-server/tests/stt_stream.rs:73-166`) and, for batch, the
  `BatchFetch` stub pattern (`stt_batch.rs:343-461`).
- Resampler + downmix + conversion are pure functions on slices —
  unit-test them directly (property: 48 kHz stereo sine → 16 kHz mono
  s16le, sample-count =⌊n/3⌋±1, no clipping, phase carries across
  callback boundaries).

### STT3a — capture + resample + batch insert (M)

Files: `crates/lh-app/Cargo.toml` (+`cpal`), new
`crates/lh-app/src/capture.rs` (trait, `CpalCapture`, linear
resampler sized for arbitrary input rates, downmix, RMS),
new `crates/lh-app/src/dictation.rs` (executor: `RecorderMachine` +
batch sink via `PcmAccumulator`; destination enum:
Composer / QuestionThinking / QuestionAnswer / QuestionOther),
`app_view.rs` (field + `toggle_dictation` + finish-before-submit in
`submit_composer`/`submit_active_question` + cancel on navigation),
`composer.rs:385-405` (wire `on_click`, phase label swap),
`runtime.rs` (`UiEvent::DictationSettled`, `transcribe_batch` bridge
method), `main.rs` (`mod capture; mod dictation;`), plus the one
`lh-server` getter from §2.4.
Behavior: click Dictate → snapshot config → open capture → record
(meter-ready later; phase label only in 3a) → click again / Mod+D →
stop → `transcribe_batch` → `join_dictation` append → focus returns
to the field. Errors surface via existing `action_error` line
(`app_view.rs:84`). Deepgram engine in 3a: honest error
`"Dictation needs a Deepgram key"`-style setup refusal until 3b —
or swap 3b first, per §4.

### STT3b — streaming driver wiring (M)

Files: `dictation.rs` executor gains the streaming sink
(`DeepgramSessionHandle` created via bridge `handle.spawn`, §1.2;
forwarder thread: capture callback → std::sync::mpsc → spawned task
`push_pcm`), `runtime.rs` (`start_deepgram_session` bridge method +
settle event), finish-before-submit becomes truly async
(`submit_*` awaits `finish_for` settlement then reads the ref value —
the one place GPUI async plumbing bites; pattern after oracle
`dictation-flow.test.tsx:267-308` fixed-destination cases).
Lifecycle: session spawn ∥ capture open, `start()` only once frames
flow; `on_ready` → `RecorderMachine::on_ready` (phase Connecting →
Recording); cancel → `handle.cancel()` + generation bump.
Also here: the warm-mint persistence fix (§1.5) if not done server-side.
No interim text (by design, §1.2) — phases + error/keyless states
(setup-row click → Settings Providers→Dictation row, cf. inert row
at `settings.rs:785-789`) are the UX surface.

### STT3c — meter + UX polish (S–M)

Files: `composer.rs` Dictate slot expands to the oracle bar
(idle quiet button / active destructive Stop pill + pulsing dot /
stopping spinner-disabled, `dictation.tsx:355-369`+), new small
custom element for the 48-cell 60 ms RMS strip (ring buffer fed by
the capture RMS, `rms_to_meter` from lh-core; tick isolated from the
page render like the oracle's interval, `dictation.tsx:340-345`),
Mod+D + Esc-cancels-dictation-only key handling (root div
`on_key_down`, scoped — not the full spec interceptor), error label
swap + keyless deep-link, `DICTATION_ACTIVE_ELSEWHERE` refusal label.
The meter element in GPUI: a `div` row of 48 2px bars repainted on a
60 ms `cx.spawn` timer while active is sufficient; a true custom
`Element` only if profiling shows repaint cost (spec 06:1817).

### Parity tests to port (oracle → Rust)

Already ported server-side: `stt_stream.rs` (queue flush/drop-oldest
`:186`, finals join `:215`, safety settle `:251`, reconnect-once
`:277`, terminal-with-transcript `:327`, never-opened `:349`,
cancel-discards `:373`, token-failure `:388`); `stt_batch.rs`;
lh-core machine/meter/join tests (`dictation.rs:1479-1631`).
New in STT3 (executor + capture, fake-backed):
`dictation-flow.test.tsx:191` cancel-during-batch aborts upload,
late text ignored; `:204` failed batch ≠ empty success; `:215` terminal
failure appends finals and rejects finish; `:258` no-engine/no-key
refuses before mic; `:267,284` fixed side destination, main finish
never waits; `:308` destination retained across focus change;
`:318` language snapshot + single flush; `:429,469,481,497` cancel/
unmount during setup opens nothing late;
`dictation-continuations.test.tsx:98-166` finish-before-submit
abort/retention per surface; `dictation-pcm-worklet.test.ts:6`
short-final-frame flush exactly once (→ resampler/capture flush);
`dictation-warm.test.ts` (already lh-core `WarmMinter` tests;
re-add executor-level warm after settle if §1.5 fix lands);
`chat-input-performance.test.tsx:252` latest-draft append semantics
(native equivalent: read value at settle time, never a stale mirror).

---

## 6. Spec corrections needed (file:line) + blockers

Corrections (doc-only, for the STT3 batches to carry):

1. `spec/06-ui-design.md:1795` — "→ `tokio-tungstenite` WebSocket
   directly to Deepgram using short-lived tokens minted via
   `lh-server`" is superseded: the socket, mint and warm cache are
   hosted in `lh-server` (`stt.rs:955-962`); the GPUI recorder only
   feeds PCM frames via `DeepgramSessionHandle`. Also
   `tokio-tungstenite (0.30.0)` vs workspace pin `0.28`
   (`Cargo.toml:49`), and the `rubato (verify)` hedge is resolved by
   PORT-PLAN's "linear resample first" (`PORT-PLAN.md:232-233`).
2. `spec/06-ui-design.md:1579` — `DictationService` owns "warm
   Deepgram token (3min TTL)": warm cache now lives server-side in
   `AppDeepgramMint` (`stt.rs:1110-1116`) — and per §1.5 it currently
   resets per session; spec should state the intended persistence.
3. `spec/06-ui-design.md:1066-1071` (§2.10 dictation) — Deepgram-only
   engine paragraph predates the 5-engine oracle (PORT-PLAN:229-231
   already flags this); needs the batch-engine + setup-error +
   snapshot-staleness law.
4. `spec/06-ui-design.md:1559` — tree comment "cpal dictation" reads
   as present; it is aspirational (no cpal in tree, §3).
5. `spec/06-ui-design.md:1935-1938` — open question 6 (cpal vs
   `gpui-component/speech`, AEC) is decided by PORT-PLAN 09 Dec
   (cpal, linear resample, no AEC, recorded risk); mark decided.
6. `spec/06-ui-design.md:105,1240,1770,1785-1787` — Esc/Mod+D
   interceptor law describes infrastructure that does not exist in
   `lh-app` yet (zero key-handling code); note as STT3c-scoped
   minimum vs full interceptor.
7. `spec/03-turns-streaming-and-recovery.md:1273-1277` — STT route
   rows are accurate post-H5T; no correction, but the transcribe row
   should note the in-process `App::transcribe_batch` surface STT3
   actually calls (desktop mode never traverses HTTP).

Blockers / risks, ranked:

1. **cpal build on Linux/CI** — ALSA dev libraries required; weak dev
   machine + container CI may lack them. Mitigation: confine cpal to
   `lh-app`, confirm CI image has `libasound2-dev` before STT3a
   starts. (Not a code blocker; an environment one.)
2. **Runtime-context spawn** — `start_deepgram_session` must run
   inside Tokio (§1.2); naive GPUI-thread wiring panics. Solved by
   the bridge pattern, but it shapes the executor design from day 1.
3. **Finish-before-submit async plumbing** — both submit paths are
   synchronous today (`app_view.rs:584,707`); making them await
   dictation settlement without double-send/reentrancy bugs is the
   subtlest STT3b piece (oracle continuations tests exist).
4. **Warm-token persistence** (§1.5) — latency-only, but the
   `WarmToken` effect is currently unactionable.
5. **No-AEC audio quality** — accepted risk (delegated); Deepgram
   Nova-3 is reasonably robust, but hot-mic clipping and room echo
   will differ from the browser path. Manual verification on real
   hardware only; can't be gated in CI.
6. **Settings editor is inert in GPUI** (`settings.rs:785-789`
   "Dictation language" row) — keyless deep-link target exists only
   as the Providers section; full dictation settings editing is a
   separate gap, not STT3 scope, but the error deep-link in STT3c
   should land on the best existing surface.

No backend blockers. The capture core (trait + resampler + downmix +
RMS) is the only genuinely new algorithmic code; everything else is
executor wiring over tested machinery.

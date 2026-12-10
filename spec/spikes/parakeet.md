# STT4 spike — Parakeet (local sherpa-onnx) feasibility

Date: 10 Dec 2026. Read-only design spike (no workspace code edited; throwaway
probes in `/tmp/opencode/stt4-probe/`, `CARGO_BUILD_JOBS=2`, target on tmpfs).
Scope: the on-device Parakeet batch engine only (`transcribe_batch` engine
`"parakeet"` + the local-model status/download/remove faces). Streaming is
Deepgram-only and unchanged.

Delegated authority: `PORT-PLAN.md:229-237` — "STT4 local Parakeet
sherpa-onnx worker spike-gated (fallback: honest-unavailable deviation,
never silent Deepgram substitution)"; "model download pinned HF revision,
existing TS-downloaded models recognized by size". Oracle: `learnharness/`
(read-only) is truth for behavior.

## Verdict up front: ADOPT — worker process, official `sherpa-onnx` crate

The official k2-fsa Rust bindings exist and are current: `sherpa-onnx`
(= the TS runtime's own C++ core) at **2.0.3** (published 2026-11-22),
Apache-2.0. Probed end-to-end on this Linux x86_64 box:

| Question | Measured answer |
|---|---|
| Cold build (incl. build-time prebuilt download + extract + link), jobs=2 | **31.5 s static**, 21.6 s shared, 42.6 s for =2.0.1 |
| Shipped size | static: one **30 MB stripped** binary · shared: 5 MB binary + 32 MB `.so` beside it |
| Real decode (pinned model files, HF `test_wavs/en.wav`, 3.85 s) | recognised **RTF 0.07** (2 threads), recognizer create 1.5 s, peak RSS **~1.05 GiB** with model resident |
| Model download | **670,576,784 B** (639.5 MiB), 4 files; SHA-256 of every file reproduced locally and matches the TS-pinned spec byte-for-byte |
| Build-time network | one version-tagged archive from GitHub releases (24.3 MB static / 9.7 MB shared tarball); env-seedable for offline CI |

Recommendation in one line: **new `lh-stt-worker` binary crate** (the only
crate linking sherpa), supervised by `lh-server` exactly as the TS
`runtime.ts` supervises `worker.cjs`; model download/status/remove live in
`lh-server` behind the already-existing `LocalTranscriber` seam
(`crates/lh-server/src/stt.rs:735`). Dev-recommended linkage: **shared on
Linux/Windows, static on macOS** (glibc-floor and CRT evidence in §3.3).
This discharges D62/D81 (§9) with no new deviations except one
glibc-floor caveat that the shared linkage avoids.

---

## 1. Oracle contract (what must not regress)

### 1.1 Engine facts

- Parakeet is one of five dictation engines (`parakeet` label
  "Parakeet (on-device)", `src/core/dictation.ts:3`); batch-only — the
  streaming client refuses it at the route (`src/server/batch-stt.ts:135`
  deepgram is not batch; parakeet goes through `deps.local` :157-161).
- Input contract is the shared capture contract: mono s16le PCM at
  16 000 Hz, ≤ `DICTATION_MAX_PCM_BYTES` = 10 min × 16 kHz × 2 B =
  19 200 000 B (`crates/lh-core/src/dictation.rs:96,100`, same constants
  TS-side). Rust `transcribe_batch` already converts to `&[i16]` before
  the local seam (`stt.rs:839-846`).
- Pre-mic refusal (TS): engine parakeet → fetch `/api/stt/local`; if
  `model.state !== "ready"` throw `DictationSetupError("Download the
  Parakeet speech model")` before opening the mic — never a silent
  fallback to another engine (`components/dictation-engines.ts:198-209`,
  :198 comment: "No other engine is tried").
- Language/model settings are ignored for parakeet: the snapshot
  staleness check exempts language (`batch-stt.ts:36`; Rust mirror
  `stt.rs:584`), and the model auto-detects among 25 European languages
  (`docs/parakeet-model.md`, settings row `dictation-settings.tsx:141`).

### 1.2 Model spec (pinned, hashed, size-recognised)

`PARAKEET_V3` (`src/server/local-stt/model.ts:24-35`):

| Field | Value |
|---|---|
| id / label | `parakeet-tdt-0.6b-v3-int8` / `Parakeet v3` |
| HF repo | `csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8` |
| pinned revision | `ed5d745623472f97cfc2e6c2916ee248798fc5a8` |
| files (name / size / sha256) | `tokens.txt` 93 939 `d5854467…d35d` · `decoder.int8.onnx` 11 845 274 `0222a861…c0b5` · `joiner.int8.onnx` 6 355 277 `cbd02f36…98` · `encoder.int8.onnx` 652 282 294 `1afbe69c…f479` |
| totalBytes | **670 576 784** (`modelBytes()`, `model.ts:41-43`) |

Recognition of an existing install is **size-only**: `installed()` lstats
the directory and requires every file to be a regular file of exactly the
spec size — no hashing on the poll path (`model.ts:73-83`, comment :71-72
"without re-reading hundreds of MiB on each poll"). This is the delegated
"existing TS-downloaded models recognized by size" — a TS-downloaded
model under the same data dir is recognised by Rust unchanged (§4.2).
Hashes are verified once, at download publish (`model.ts:119`).

On-disk layout: `<LH_DATA_DIR>/dictation/models/parakeet-tdt-0.6b-v3-int8/`
(`config.ts:143-144` `DICTATION_MODELS_DIR` + `http.ts:18` join with the
spec id); downloads stage into the sibling `<dir>.partial` and publish by
rename (`model.ts:65,125-141`).

### 1.3 Download / status / remove HTTP faces

Routes: `GET /api/stt/local`, `POST|DELETE /api/stt/local/model`
(`app/api/stt/local/route.ts`, `app/api/stt/local/model/route.ts`), all
`Cache-Control: no-store`, all envelopes under `{"model": …}` with the
error key literally **`error`** (not `message`):

- Status (`http.ts:25-28` over `model.ts:160-164` + `core/local-stt.ts:4-11`):
  `missing{totalBytes,error?}` | `downloading{receivedBytes,totalBytes}` |
  `ready{totalBytes}`, then `id`+`label` appended (key order:
  state, receivedBytes/totalBytes, error?, id, label). GET never starts
  I/O ("Only the explicit model-download action starts network I/O",
  `http.ts:30`).
- POST (`http.ts:31-36`): if a removal is in progress →
  `409 {"error":"Model removal is in progress"}`; otherwise starts the
  download **fire-and-forget** (`.catch(()=>{})`, errors surface only in
  later status polls) and immediately echoes status.
- DELETE (`http.ts:39-50`): single-flight removal fence — stop the
  transcriber worker first, then `model.remove()` (abort any active
  download and await its cleanup, rm dir + partial; absent = success,
  `model.ts:169-177`). Concurrent DELETEs share the same removal.
  Success → status echo (`missing`); failure →
  `500 {"error":"Could not remove the on-device speech model"}`.
- Settings UI polls GET every 1 s while mounted, single button
  Download/Cancel/Remove by state, progress bar from
  receivedBytes/totalBytes (`dictation-settings.tsx:88-145`).

Download mechanics to port (`model.ts:45-156`): sequential files in spec
order from
`https://huggingface.co/{repo}/resolve/{revision}/{name}` (:37-39),
redirects followed; per-chunk stall watchdog 60 s ("Model download
stalled", :47,90); total timeout 60 min (:46,127); stream counts bytes —
over-size aborts ("Download is larger than expected", :106), short body
"Download ended early" (:118), hash mismatch "Model integrity check
failed (checksum mismatch)" (:119), HTTP failure "Download failed:
HTTP {status}" (:98); write with `wx` into `.partial`; publish only
after the abort check via rm-dir + rename (:134-136); partial always
cleaned up (:139). `lastError` kept truncated to 300 chars and *not* set
for user cancellation (`DOWNLOAD_CANCELLED`, :45,148-151) — a cancelled
download reads back as plain `missing`.

### 1.4 Inference worker semantics (the part Rust must mirror)

TS splits server vs native child deliberately: "Native inference lives
in a disposable child, never in the server process" (`runtime.ts:1`).

- **Supervisor** (`runtime.ts`): forks `worker.cjs` with stdio
  ignore/ignore/ignore/ipc (:74-77) and a sanitised env allowlist
  (`transcriberEnv` :12-18: ELECTRON_RUN_AS_NODE, PATH, Path, SystemRoot,
  TMPDIR, TEMP, TMP, HOME, USERPROFILE, NODE_ENV — no keys/secrets ever
  reach the child). One clip in flight: busy → "On-device dictation is
  already busy" (:135); invalid size (odd or > 19.2 MB) → "Invalid
  on-device audio size" (:134); empty PCM → `""` without spawning (:136).
  Request deadline 5 min (:7,140); abort/timeout SIGKILLs the child
  because "a synchronous native decode may not handle SIGTERM or IPC
  promptly" (:68-70,112). Child exit/error mid-request → "On-device
  dictation stopped unexpectedly" (:9). Idle child exits after 5 min
  (:6,146-150). `stop()` aborts the pending op, SIGKILLs, and waits for
  close ≤10 s (:153-166). Replies are id-matched; error text truncated
  to 300 chars (:80-87).
- **Worker** (`worker.cjs`, the only module loading sherpa, :2): recognizer
  created lazily per model dir and cached; creation failure clears the
  cache (:13-36). Config: feat 16 kHz/80-dim, transducer
  encoder/decoder/joiner + tokens, `numThreads: 2`, provider `cpu`,
  `modelType: "nemo_transducer"` (:16-30), offline (non-streaming)
  recognizer, `decodeAsync` (:53).
- **Decode loop** (`worker.cjs:44-58` + `split.cjs`): PCM ≤ 600 s
  re-checked worker-side (:7,45); s16→f32 by /32768 (`split.cjs:33-38`);
  split into ≤30 s ranges at the quietest 20 ms frame in the last third
  (`split.cjs:6-31` — "Parakeet attends over the whole input"); ranges
  <0.3 s or peak <0.01 are inaudible-skipped (hallucination guard,
  `worker.cjs:8-10,38-42`); surviving ranges decoded, texts trimmed and
  joined with single spaces (:54-57).
- **Admission gate** (`http.ts:52-58`): abort check → removal fence →
  missing-model check (`directory()` non-null only when installed and
  not downloading, `model.ts:165-167`) → exact error strings
  "Model removal is in progress" / "The on-device speech model is not
  downloaded".
- **Batch-route error masking**: through the HTTP route, *any* local
  failure lands in the catch-all generic 502 "Transcription could not be
  completed…" except client-abort 499 / timeout 504
  (`batch-stt.ts:154,189-193`). In-process desktop calls reach
  `transcribeParakeet` directly, so its exact strings are user-visible
  there — the Rust `App::transcribe_batch` surface is the desktop path.

All of the pure decode-loop pieces are **already ported and tested** in
Rust: `pcm16_to_f32`, `split_at_quiet_points`, `audible_range`,
`LOCAL_STT_MIN_SECONDS`/`LOCAL_STT_MIN_PEAK`/`LOCAL_STT_MAX_SECONDS`
(`crates/lh-core/src/dictation.rs:1079-1167`, parity test :1747). STT4
adds only the recognizer call and the process plumbing.

### 1.5 Packaging facts (TS side)

Model is **not bundled** — explicit download only
(`docs/parakeet-model.md:5`; `electron-builder.yml` ships only the three
license notice files, :91-98). TS runtime: npm `sherpa-onnx-node`
**2.0.1** + platform package (`package.json:76`), bundling ONNX Runtime
**1.28.2** (`docs/parakeet-model.md:11-12`).

---

## 2. Model facts (verified against Hugging Face, 10 Dec 2026)

Queried `https://huggingface.co/api/models/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/tree/ed5d7456…?recursive=true`
and downloaded all four files to scratch; local SHA-256s reproduce the
TS spec exactly (encoder `1afbe69c…f479` etc., §1.2 table).

| Fact | Value | Source |
|---|---|---|
| Base model | `nvidia/parakeet-tdt-0.6b-v3` (NVIDIA Parakeet TDT 0.6B v3) | HF `base_model` tag; `docs/parakeet-model.md:9-10` |
| Export | int8 ONNX conversion by the sherpa-onnx project (`csukuangfj`), offline transducer encoder+decoder+joiner | HF card; `model.ts:23` |
| Pinned revision alive | `sha == ed5d7456…` at query time (repo last modified 2026-11-07; pinned tree immutable) | HF API `sha` field |
| Sizes | tokens 93 939 · decoder 11 845 274 · joiner 6 355 277 · encoder 652 282 294 = **670 576 784 B** | HF tree `size` + local download |
| Languages | 25 European: bg hr cs da nl en et fi fr de el hu it lv lt mt pl pt ro sk sl es sv ru uk (auto-detected; no language param) | HF tags/cardData |
| Weights license | **CC-BY-4.0** | HF `license:cc-by-4.0` tag; `docs/parakeet-model.md:9` |
| Runtime license | sherpa-onnx **Apache-2.0**; ONNX Runtime **MIT** | `docs/parakeet-model.md:11-12`; crate metadata §3 |
| Room on disk post-install | 670.6 MB (+ transient `.partial` twin during download = ~1.34 GB peak) | §1.2 layout |
| Offline vs streaming | offline recognizer only; input 16 kHz mono (16 kHz is what LH feeds; sherpa resamples internally if fed more, probe §3.4) | `worker.cjs:16-30` |

Bundling vs download-at-runtime: CC-BY-4.0 permits redistribution with
attribution, but TS parity (not bundled, explicit download, removable)
is also the better product shape — 670 MB out of the installer, and the
download is the only network act in the whole feature. Keep TS's choice.

Test assets in the same HF repo (not downloaded by TS): `test_wavs/`
{en,de,es,fr}.wav (184 608 B for en) — reused by the probe and proposed
for the env-gated real-model test (§6).

---

## 3. Rust crate evaluation

### 3.1 Official bindings: `sherpa-onnx` + `sherpa-onnx-sys` (k2-fsa)

- Publisher is the sherpa-onnx project itself (`csukuangfj`, Fangjun
  Kuang); repo `github.com/k2-fsa/sherpa-onnx`; license **Apache-2.0**
  (crates.io API, both crates). Created 2026-02-23; **2.0.3 published
  2026-11-22** (34 480 downloads of that version; ~1.05 M all-time for
  `-sys`); **2.0.4 published 2026-12-09** (199 downloads when checked —
  too fresh to pin blind). Safe wrapper is 3 629 LOC over the C API.
- API needed is exactly the upstream example's
  (`rust-api-examples/examples/nemo_parakeet.rs` in k2-fsa/sherpa-onnx):
  `OfflineRecognizerConfig::default()` (feat defaults are already
  16 000 Hz / 80 dim — `offline_asr.rs:623-644` in the 2.0.3 crate
  source, matching TS `featConfig` `worker.cjs:17`), transducer paths,
  `tokens`, `model_type = "nemo_transducer"`, `provider = "cpu"`,
  `num_threads = 2`; then `create_stream()` →
  `accept_waveform(16000, samples)` → `decode(&stream)` →
  `get_result()` (`offline_asr.rs:690-739`). `create` returns
  `Option` (clean failure, probe §3.4). Decode is synchronous — correct
  for a single-threaded worker loop; TS's `decodeAsync` exists only to
  keep the Node event loop alive, which a dedicated child doesn't need.
  `OfflineRecognizer`/`OfflineStream` are `Send + Sync` via documented
  unsafe impls (`offline_asr.rs:694-696,754-756`) — usable from a
  worker thread if ever wanted, unneeded for the process design.
- Default features: `static` (shared opt-in). One `links = "sherpa-onnx"`
  unit per build graph → the workspace must pin a single version
  (house style already pins exact: `ratex* =0.1.16`, `merman =0.12.0`).

### 3.2 Build mechanism (`sherpa-onnx-sys` 2.0.3 `build.rs`, read in full)

No C++ compilation. At build time `build.rs` downloads a **prebuilt
archive** from `github.com/k2-fsa/sherpa-onnx/releases/download/v{ver}/…`
(`build.rs:13,131-141,143-219`), caches it under
`<target>/sherpa-onnx-prebuilt/` (165 MB measured on disk incl. the
tarball), and links. Archive names are per-OS/arch for static and shared
(`build.rs:376-436`): linux x64/aarch64, osx x64/arm64, windows
x64/arm64 — every LH desktop target exists. Escape hatches:
`SHERPA_ONNX_LIB_DIR` (point at pre-extracted libs) and
`SHERPA_ONNX_ARCHIVE_DIR` (pre-seeded tarballs, offline CI) (:47-48,
112-129,195-206); docs.rs builds skip everything (:51-55).

Measured archive sizes (HEAD requests + local download):

| Archive (linux x64) | Tarball | Extracted |
|---|---|---|
| v2.0.1 static | 22 694 241 B | — |
| v2.0.3 static | 24 301 893 B | 142 MB (`libonnxruntime.a` 112 MB) |
| v2.0.3 shared | 9.7 MB | 32 MB (`libonnxruntime.so` 26 MB, `libsherpa-onnx-c-api.so` 5.6 MB, cxx-api 271 KB) |

Static links `stdc++/m/pthread/dl` on Linux (:453-459); only system
runtime deps are libc/libstdc++/libm (probe `ldd`).

### 3.3 The glibc floor decides static-vs-shared per OS

Dynamic-symbol floors measured with `objdump -T`:

| Binary | Max GLIBC | vs TS npm 2.0.1 |
|---|---|---|
| crate **static** archive (2.0.1 and 2.0.3 both) | **2.43** (9 math symbols) | TS needs only **2.16** (`libonnxruntime.so`, `libsherpa-onnx-c-api.so`); `.node` glue max 2.32 |
| crate **shared** archive .so files | **2.17** (c-api), 2.16 (onnxruntime), 2.14 (cxx-api) | parity with TS |
| installed Rust `learnharness` (built on this box) | 2.44 | the app's floor is already its build runner's glibc |

The static archives are built on current GitHub runners; the shared
ones (like the npm packages) are built for an old-glibc baseline. If
release CI builds on ubuntu-24.04 (glibc 2.39), static sherpa would
silently become the app's binding floor (2.43) and older-Linux users
would lose Parakeet vs TS. **Shared on Linux avoids this entirely.**
Two further per-OS notes:

- **Windows**: sherpa's static flavour is `win-x64-static-MT-Release`
  (`build.rs:395-397`) — MSVC static-CRT `/MT`, while Rust's MSVC
  target defaults to dynamic CRT. Shared Windows builds copy the DLLs
  beside the binary (`build.rs:82-84,857-890`) and Windows searches the
  exe directory by default. → shared on Windows.
- **macOS**: no glibc issue; static osx-arm64/x64 archives exist
  (`build.rs:389-394`) → one Mach-O worker binary to codesign/notarize
  instead of three dylibs. → static on macOS.

Feature selection per target is expressible in the worker crate's
Cargo.toml (`[target.'cfg(target_os = "macos")'.dependencies]` static,
linux/windows shared).

One shared-mode wart found by probe: `build.rs` emits
`-Wl,-rpath,$ORIGIN` for Linux/macOS (:64-68,501-507), but the probe
binaries carried **no RUNPATH** (`readelf -d` empty) on this toolchain
— the copied `.so` files sat beside the binary yet the loader didn't
find them until `LD_LIBRARY_PATH` was set. Integration must compensate:
supervisor sets `LD_LIBRARY_PATH` (prepend worker dir) for the child on
Linux, or xtask patchelf's the packaged worker. On macOS shared would
need the same care — another reason macOS goes static.

### 3.4 Probe evidence (this spike, `/tmp/opencode/stt4-probe/`)

Standalone crates (not workspace members), jobs=2, this 16-core box:

- `sherpa-onnx = "=2.0.3"` default (static): cold `cargo build` 31.5 s
  incl. archive download/extract/link. Bogus-path recognizer create →
  clean `None`, C++ diagnostics on **stderr** (integration: child stderr
  must be nulled, exactly like TS's ignore stdio `runtime.ts:76`).
  Stripped binary 30 MB (dev-profile 43 MB). Real decode of HF
  `test_wavs/en.wav` (24 kHz file; sherpa resamples internally):
  `"Ask not what your country can do for you, ask what you can do for
  your country."`, RTF 0.069–0.077 over repeated trials, recognizer
  create 1.47–1.64 s, peak RSS 1050 MiB (python `resource`).
- `=2.0.3` shared: cold build 21.6 s; identical decode output/RTF once
  `LD_LIBRARY_PATH` pointed at the copied `.so` dir (see RUNPATH wart).
- `=2.0.1` static (TS's version): builds+links fine (42.6 s, 41 MB dev
  binary); decode not re-run (2.0.3 evidence stands; §7 re-probe).
- `strings` in the 2.0.3 binary shows onnxruntime **1.28.2** — the same
  version TS bundles via `sherpa-onnx-node` 2.0.1
  (`docs/parakeet-model.md:12`), i.e. patch-level sherpa diffs are the
  only numeric risk between TS-node 2.0.1 and crate 2.0.3.

### 3.5 Alternatives considered and rejected

- **`parakeet-rs` 0.5.0** (2026-12-08, MIT OR Apache-2.0, via the `ort`
  crate): a from-scratch Rust TDT decoder over raw ONNX graphs. Active
  and fast, but it reimplements greedy decoding — output can diverge
  from sherpa's C++ decoder that TS ships. The parity anchor for this
  engine is *the same decoder*, so rejected. (It also still downloads
  ONNX Runtime binaries at build time via `ort`, so no build-simplicity
  win.)
- **Community `sherpa-rs` forks** (`chobits-sherpa-rs` 0.7.0,
  `lxxyx-sherpa-rs` 0.6.8 on sherpa-onnx 1.12.23): superseded by the
  official crate above; stale by a major version.
- **Keep the TS `worker.cjs` + `sherpa-onnx-node`** spawned by Rust:
  technically possible (the app already ships Node for pi-host), but it
  keeps TS code and Node IPC semantics in the dictation path forever,
  against the port's direction, and the supervisor would still have to
  be rewritten in Rust. Rejected.
- **In-process linking** (lh-server links sherpa, `spawn_blocking`
  decode): rejected on TS's own reasoning (`runtime.ts:1,68-70`) — a
  C++ abort/OOM in decode would kill the desktop app, a wedged decode
  can't be SIGKILLed, ~1 GiB model RSS would sit in the app process,
  and every `lh-server` test binary would pay the 112 MB static link.
  The worker process confines all of that to a disposable child.

---

## 4. Integration design

Dependency law check (`spec/07-architecture.md:417-431`): a new
`lh-stt-worker` bin crate at the `lh-media` tier, depending only on
`lh-core` + `sherpa-onnx`, violates nothing — lower layers never import
higher ones, and `lh-server` (composition root) supervises it by path,
the same shape as `lh-pi-client` → `sidecar/pi-host`. No new crate is
needed for model management; it joins `lh-server` beside `stt.rs`.

### 4.1 New `lh-stt-worker` crate (inference only)

Files: `crates/lh-stt-worker/Cargo.toml` (bin; sherpa pinned
`=2.0.3` hoisted in workspace deps with the house comment style;
target-cfg static/shared per §3.3), `src/main.rs`.

- argv[1] = model dir (fixed for the child's life; supervisor respawns
  on change — TS sends dir per message and caches by dir
  `worker.cjs:13-15`, behaviourally equivalent since LH has exactly one
  managed model dir).
- Loop: read one framed request from stdin → decode → write framed
  reply to stdout → flush. EOF on stdin → exit 0 (TS: disconnect →
  `process.exit(0)`, `worker.cjs:77`).
- Framing (process-private, binary): request = `u32le len | u64le id |
  u8 kind=1 | u32le pcm_len | pcm bytes`; reply = `u32le len | u64le id
  | u8 status(0 ok / 1 error) | utf8 payload`. One request in flight by
  construction (supervisor enforces busy law). ~40 lines each side.
- Decode: lazily create recognizer for argv dir (config §3.1 weights;
  create `None` → error reply, cache stays empty — TS `worker.cjs:32-34`
  clears cache on createAsync rejection); for each
  `lh_core::dictation::split_at_quiet_points` range passing
  `audible_range`: `create_stream` → `accept_waveform(16000, …)` →
  `decode` → trimmed text; join non-empty with `" "` (`worker.cjs:44-58`).
  Float conversion via `pcm16_to_f32` (lh-core).
- stderr: C++ diagnostics go to fd 2; supervisor spawns with stderr
  nulled (TS parity `runtime.ts:76`). tracing never crosses the pipe.
- Non-goals: no model download, no settings reads, no env beyond the
  supervisor's allowlist. The child must never inherit keys
  (`runtime.ts:11` comment).

Crate excluded from workspace `default-members` (like `lh-app`) so
day-to-day `cargo check`/weak-machine builds don't pay the sherpa
download+link; packaging/CI builds it explicitly (`-p lh-stt-worker`).

### 4.2 `lh-server` model service + supervisor (`src/local_stt.rs`, new)

One owner struct on `App` (precedent: `deepgram_warm` slot,
`app.rs:314-320`), constructed in `App::start` from
`config.data_dir` — **not** per-call like today's
`BatchDeps::production()` (`app.rs:1250`) — because download progress,
the removal fence, and the worker must persist across calls (TS holds
them in a `globalThis` singleton, `http.ts:13-21`).

```rust
pub struct LocalSttService {
    spec: ParakeetSpec,            // §1.2 consts
    dir: PathBuf,                  // <data>/dictation/models/parakeet-tdt-0.6b-v3-int8
    partial: PathBuf,              // <dir>.partial
    state: Mutex<ModelState>,      // active download{received: Arc<AtomicU64>, abort, join}
                                   // last_error, removal: Option<shared removal op>
    worker: Mutex<Option<Worker>>, // supervisor child (below)
    fetch: Arc<dyn ModelFetch>,    // reqwest prod / stub tests (BatchFetch precedent, stt.rs:641)
    worker_path: PathBuf,          // discovery §4.4
}
```

Methods mirror §1.3/§1.4 exactly:

- `status() -> LocalSttStatus` (typed mirror of `core/local-stt.ts:4-11`
  added to lh-core dictation types): downloading if active; else
  `installed()` (§1.2 size-only check via `symlink_metadata` to match
  `lstat` semantics — a symlinked file is *not* installed in TS);
  else missing (+ `last_error`).
- `download()`: single-flight (second caller joins the same op);
  no-op if installed. Spawned task implements §1.3 mechanics with
  tokio timeouts (stall 60 s per chunk, total 60 min), `create_new`
  writes, sha256 via the workspace `sha2` dep, `receivedBytes` in an
  `AtomicU64`, publish-by-rename, partial cleanup on every path,
  `last_error` = message[..300] except cancellation. HTTP errors are
  captured into status, never returned synchronously.
- `remove()`: shared single-flight op: set fence → `worker.stop()` →
  abort download (await) → rm dir+partial. Concurrent callers join.
  Result `Err` only from filesystem failure → http 500 envelope.
- `transcribe(pcm: &[i16])` implements the existing
  `stt::LocalTranscriber` trait (`stt.rs:735-737`), replacing
  `UnavailableLocalTranscriber` in production wiring: fence check →
  `installed()` else `Missing` → supervisor call (§4.3). Error mapping
  (decision, §9): missing/removal strings propagate verbatim (TS
  `http.ts:54-56`, already pinned by `stt_batch.rs:618-642`); busy /
  crash / timeout map to the TS route's generic 502
  (`GENERIC_TRANSCRIPTION_FAILURE`, `stt.rs:501-502` ← `batch-stt.ts:192`).

`BatchDeps::production()` gains the service as its `local` (signature
change at the one production call site, `app.rs:1250`);
`UnavailableLocalTranscriber` remains available for tests or is retired
with its test updated to the missing-model behaviour through the real
service on an empty temp data dir (preferred — same assertions).

### 4.3 Worker supervisor (inside the service, mirrors `runtime.ts`)

| TS law | Rust mechanism |
|---|---|
| busy → reject, no queue (`runtime.ts:135`) | `try_lock` admission flag; second caller gets busy error (→ generic 502) |
| empty PCM → `""`, no spawn (:136) | early return (batch service already 400s empty at `stt.rs:831`; trait-level parity anyway) |
| invalid size → error (:134; `worker.cjs:45`) | check before spawn (>19.2 MB / odd impossible here — `&[i16]` is even by construction) |
| 5 min request deadline → SIGKILL (:7,112) | `tokio::time::timeout(300 s)` around the reply wait; on elapse `kill()` child, clear slot |
| crash/exit mid-request (:9,88-101) | reply channel closes / child exit observed → "stopped unexpectedly" (→ generic 502) |
| idle exit 5 min (:6,146-150) | after each reply, spawn-timeout task kills child if still idle at 300 s; cancelled on next use |
| `stop()` for removal (:153-166) | abort pending (kill), await exit ≤10 s |
| env allowlist (:12-18) | `Command::env_clear()` + same names; `LH_STT_WORKER_PATH` resolution happens server-side before spawn, never inherited |
| stderr ignored (:76) | `Stdio::null()` |
| reply id-match + error ≤300 chars (:80-87) | framing id check; truncate |

Cancellation nuance: the trait takes no signal (`stt.rs:736`), and the
desktop path is in-process — GPUI recorder cancel discards
generation-side already (STT3). HTTP client disconnect likewise has no
in-flight abort seam today (same limitation class as the 499 note in
`lh-http/routes/stt.rs:21-27`); the 300 s timeout + kill is the bound.
No silent behaviour change vs TS is introduced for reachable paths.

### 4.4 Worker discovery + packaging

Resolution order (server-side): `LH_STT_WORKER_PATH` env (test seam,
mirrors TS `forkImpl` injection `runtime.ts:29-33,49-50`) → sibling of
`current_exe` → `PATH`. Missing binary → honest generic failure +
tracing warn; **never** a cloud fallback (PORT-PLAN law).

xtask packaging stages `lh-stt-worker` beside the main binary (pi-host
precedent): Linux/Windows shared `.so`/`.dll` collected next to it
(build.rs already copies them into the cargo profile dir
`build.rs:754-820,857-890`; Linux supervisor prepends the worker dir to
the child's `LD_LIBRARY_PATH` to cover the missing RUNPATH, §3.3 —
dev builds work the same way). macOS static binary codesigned with the
bundle. License notices refreshed for the bundled sherpa/onnxruntime
versions beside TS's existing `docs/licenses/{sherpa-onnx,onnxruntime,
onnxruntime-third-party}.txt` pattern (`parakeet-model.md:14`,
embedding them in the packaged app).

### 4.5 HTTP + App surface (discharge D81)

`crates/lh-http/src/routes/stt.rs:190-244` stubs become delegations:
GET → `app.local_stt_status()`; POST → if removal in progress
`409 {"error":"Model removal is in progress"}` else fire-and-forget
`download()` + status echo; DELETE → `app.remove_local_stt_model().await`
→ status echo or `500 {"error":"Could not remove the on-device speech
model"}`. Preserve: `no-store` header (already), JSON key order
(state, receivedBytes?, totalBytes, error?, id, label — build with
ordered `Map`, workspace serde_json is `preserve_order`), and the
`error`-key envelopes (not the `{message}` envelope used elsewhere in
the file). Typed status struct lives in lh-core; App methods in
`app.rs` next to `transcribe_batch` (:1230-1265).

GPUI follow-up (separate small batch, not engine-blocking): replace the
unconditional refusal at `crates/lh-app/src/dictation.rs:776` with a
status-aware gate — `RecordingSnapshot` gains `parakeet_model_ready`
(from `App::local_stt_status()`); missing → setup refusal `"Download
the Parakeet speech model"` (`dictation-engines.ts:209`), ready → pass.
The GPUI settings row (Download/Remove + 1 s poll, TS
`dictation-settings.tsx:88-145`) lands with the dictation-settings
surface whenever that batch runs; until then the HTTP faces serve
headless users and the refusal deep-links to Settings as today.

---

## 5. Sequenced implementation plan

Efforts: S ≈ ≤2 days, M ≈ 3–5 days for one agent on this class of
machine, excluding review/CI maturation.

### STT4a — model service in lh-server (M)

`crates/lh-server/src/local_stt.rs`: spec consts, `installed()`,
status/download/remove state machine, `ModelFetch` seam (reqwest
streaming prod), App slot + methods, lh-core `LocalSttStatus` type.
No sherpa link yet — supervisor lands in 4b; `transcribe` still returns
the honest missing-model error when not installed (identical behaviour
to today). Tests per §6.

### STT4b — worker crate + supervisor (M)

`crates/lh-stt-worker` (framing, recognizer cache, decode loop over
lh-core pure fns), supervisor in `local_stt.rs`
(spawn/busy/timeout/idle/stop, env allowlist, discovery), production
`BatchDeps` wiring, Mac/Linux linking per §3.3, xtask staging.
Env-gated real-model test (§6).

### STT4c — HTTP delegation + GPUI gate (S)

lh-http local faces real (§4.5), echo-stub conformance test replaced,
D62/D81 discharged in `spec/parity-deviations.md` (§9), lh-app
status-aware pre-mic gate. GPUI settings row deferred to the
dictation-settings batch.

Packaging/CI (rides 4b): archive seeding via `SHERPA_ONNX_ARCHIVE_DIR`
in CI cache (keyed by crate version), desktop-matrix build of
`lh-stt-worker` on all three OSes (first macOS/Windows compile
evidence), license notices.

---

## 6. Test strategy (no network, no 670 MB in CI)

Parity sources: `tests/local-stt-model.test.ts`,
`tests/local-stt-http.test.ts`, `tests/batch-stt.test.ts:159-171`,
`src/core/local-stt.ts`.

- **Spec pin** (port of `local-stt-model.test.ts:80-84`): revision is
  40-hex; file names/order/sizes/SHA-256 consts equal §1.2; totalBytes
  = 670 576 784. Pure consts — runs everywhere.
- **Size recognition**: temp data dir; sparse files (`set_len`) at exact
  spec sizes → `ready` (content never read — this *is* the TS-downloaded
  model case); one file short → `missing`; a symlink in place of a file
  → `missing` (lstat parity); `.partial` present alone → `missing`.
- **Download** (stub `ModelFetch` chunk streams, tiny spec via
  injectable spec/dir like TS `createLocalSttModel({spec, dir, fetchImpl})`
  fixture `local-stt-model.test.ts:14-19`): publish-by-rename + status
  transitions missing→downloading→ready; `receivedBytes` progress;
  wrong-hash / short / oversized bodies rejected with the §1.3 strings
  and partial cleaned (port :45-54); stalled stream (test stall timeout
  ~10 ms) → status error "Model download stalled" (port :68-78);
  remove-during-download aborts, awaited, and leaves *no* `last_error`
  (plain missing, port :56-66); status alone never fetches (port :29-30).
- **Supervisor** (stub worker: a tiny script/harness binary speaking
  the framing, injected via `LH_STT_WORKER_PATH` seam): happy reply;
  busy second-caller rejection; child dies mid-request → generic
  failure, slot cleared, next call respawns; request-timeout kills a
  never-replying stub; idle child reaped (short test idle); `stop()`
  during a pending request unblocks removal ≤ test stop-timeout.
  Ports `local-stt-http.test.ts:29-54` fence semantics: POST during
  removal → 409; transcribe during removal → error; concurrent DELETEs
  share one removal; after removal transcribe → "not downloaded".
- **Batch service**: missing-model 502 exact string unchanged
  (`crates/lh-server/tests/stt_batch.rs:618-642` stays green through the
  real service on an empty temp dir); stub-worker happy path returns
  text (`:272` pattern); worker-crash → generic 502 mapping pinned.
- **HTTP conformance**: replace the echo test
  (`lh-http/routes/stt.rs:772-811`) — sparse-ready fixture dir → ready
  status with exact key order; POST with stub fetch → downloading echo
  then ready; DELETE → missing; 409/500 envelopes keyed `error`.
- **Worker unit**: framing round-trip bytes golden; recognizer-create
  failure → error reply frame (no panic); stdin EOF → clean exit.
- **Env-gated real decode** (`#[ignore]`): `LH_PARAKEET_MODEL_DIR`
  points at a TS-downloaded (or probe-downloaded) model dir +
  `test_wavs/en.wav` from the pinned repo; assert recognised text
  contains "country can do for you" (probe-verified string §3.4;
  substring chosen to survive sherpa patch-version punctuation drift).
  Never runs in CI; run manually at integration and on sherpa upgrades.

---

## 7. Risks, ranked

1. **Build-time download in `build.rs`.** Clean/offline builds fetch a
   GitHub-release archive (no checksum pin inside build.rs — trust is
   TLS + release tag + crates.io version lock). Airgapped CI must seed
   `SHERPA_ONNX_ARCHIVE_DIR`; `cargo vendor` workflows don't cover it.
   Document in CI setup; cache key = sherpa-onnx version.
2. **glibc floor (Linux).** Static = 2.43, shared = 2.17 (§3.3). Shared
   on Linux keeps TS parity; if a future packaging decision forces
   static, record the deviation then (older-glibc Linux loses Parakeet).
3. **RUNPATH/@loader_path emission ineffective in probe** (shared
   Linux). Mitigated by supervisor `LD_LIBRARY_PATH` (Linux) / static
   (macOS) / exe-dir search (Windows DLLs). Verify per-OS in the desktop
   CI matrix — macOS and Windows builds are archive-evidenced
   (`build.rs:389-418`) but **not probe-compiled here**.
4. **RAM while worker lives: ~1.05 GiB peak** (measured, model resident).
   Same footprint as TS; idle-exit (5 min) bounds it. Low-RAM machines
   feel it during dictation only.
5. **670.6 MB model download**: HF availability/rate limits, user
   bandwidth/disk (~1.34 GB transient with `.partial`). Failures land in
   status.error exactly as TS; user can retry from settings.
6. **Crate velocity**: `-sys` has published 38 versions since Feb 2026;
   2.0.4 landed the day before this spike. Pin `=2.0.3`; upgrade
   deliberately behind the env-gated decode test.
7. **C++ abort paths** (corrupt model that passes size check, OOM):
   worker dies → supervisor generic failure, app survives — the reason
   for the process split. Size-only recognition means a same-size
   corrupt encoder reaches sherpa; create failure → error reply
   (probe-verified clean `None` for missing files; corrupt-content
   behaviour is sherpa's own error path).
8. **Weak-machine RTF unmeasured**: probe box is 16-core; decode used
   `num_threads=2` (TS parity) — RTF 0.07 leaves ~14× headroom, and the
   10-min cap clip at RTF 0.5 would still finish in 5 min < the 300 s
   deadline for any clip ≤10 min only if RTF ≤0.5. A 2-core check is an
   integration-time manual test, not a design blocker.
9. **License notices** must be refreshed for the shipped sherpa/
   onnxruntime versions at packaging (TS carries
   `docs/licenses/{sherpa-onnx,onnxruntime,onnxruntime-third-party}.txt`
   for its 2.0.1/1.28.2 bundle; crate 2.0.3 also bundles onnxruntime
   1.28.2 per §3.4 strings, but notices come from the release libs).

Privacy note (parity, not a risk): model download is the feature's only
network I/O and is explicit user action; inference is fully offline and
audio never leaves the machine hosting LH (`docs/parakeet-model.md:3,5`)
— strictly stronger than the cloud batch engines.

---

## 8. Caveats / unverified

- macOS (static arm64) and Windows (shared x64) archives exist per
  `build.rs` but were not compiled here (Linux-only box); first CI
  desktop-matrix build is the verification.
- sherpa 2.0.1 (TS's version) vs crate 2.0.3 decode identity verified
  only by: same ONNX files, same onnxruntime 1.28.2 strings, correct
  2.0.3 output on one test wav. The env-gated fixture test pins the
  2.0.3 output string; any future text diff vs TS-node belongs in a
  deviation line (§9).
- RTF/RSS measured on a 16-core dev box with the warm page cache;
  recognizer create 1.5 s is the cold-transcribe latency floor users
  see after idle-exit (TS identical).
- Probe artefacts (crate sources, archives, 670 MB model copy, built
  probes) live in `/tmp/opencode/stt4-probe/` and are regenerable from
  the commands in §3.4; `/tmp` is tmpfs-scratch and may vanish.

---

## 9. Deviation discharge path (D62 / D81)

Current entries (`spec/parity-deviations.md:87,107`):

- **D62** — "Rust surfaces TS `http.ts:56` unavailable message as 502"
  (TS route actually generic-502s it). **Discharge at STT4b** with
  narrowed wording: missing-model and removal-in-progress keep TS's
  exact `http.ts:54,56` strings through the service seam (desktop path
  behaviour unchanged from today's pinned tests); busy/crash/timeout
  worker failures map to the TS batch route's generic 502
  (`batch-stt.ts:192`) — which is *more* faithful than today. No new
  deviation line needed; D62 closes.
- **D81** — local faces echo absent-model shapes with no I/O.
  **Discharge at STT4c** when GET/POST/DELETE delegate to the real
  service (§4.5): TS's 409 removal and 500 remove-failure arms become
  reachable and shape-identical.

New deviation candidates to record *only if* integration evidence
forces them (none expected on the recommended design):

1. **Linux static linkage** (if chosen over shared): "TS npm sherpa
   needs glibc ≥2.16 → Rust static worker needs ≥2.43; older-glibc
   Linux loses Parakeet (honest unavailable, no fallback)." Avoided by
   shared-on-Linux.
2. **sherpa patch-version text drift**: if fixture diffing finds any
   transcript difference between crate 2.0.3 and TS-node 2.0.1 on the
   same model files, record model/sherpa version → text delta →
   same-weights/same-onnxruntime rationale. (Choose `=2.0.1` instead
   if the owner prefers version identity over the probe-proven pin —
   it built cleanly here; both need the same linking decision.)
3. **Worker-internal diagnostics**: TS worker can surface sherpa JS
   exception strings into its IPC error replies; the Rust worker maps
   failures to fixed supervisor strings. User-visible only through the
   generic-502 mapping above — internal, not a parity deviation.

Internal-only choices that are **not** deviations (no wire/on-disk/user
surface change): binary pipe framing instead of Node IPC advanced
serialization; model dir via argv instead of per-message; supervisor
`LD_LIBRARY_PATH` for the child.

---

## Sources

Oracle (read-only): `src/server/local-stt/{model,http,runtime,worker.cjs,split.cjs}`,
`src/core/local-stt.ts`, `src/server/batch-stt.ts`,
`components/dictation-engines.ts`, `components/settings/dictation-settings.tsx`,
`config.ts`, `docs/parakeet-model.md`, `package.json`,
`electron-builder.yml`, `tests/local-stt-{model,http}.test.ts`,
`tests/batch-stt.test.ts`. Rust tree: `crates/lh-server/src/stt.rs`,
`crates/lh-server/src/app.rs`, `crates/lh-http/src/routes/stt.rs`,
`crates/lh-core/src/dictation.rs`, `crates/lh-app/src/dictation.rs`,
`spec/07-architecture.md`, `spec/parity-deviations.md`, `PORT-PLAN.md:229-237`.

External: crates.io API for `sherpa-onnx`/`sherpa-onnx-sys` (2.0.3
2026-11-22, 2.0.4 2026-12-09) and `parakeet-rs` 0.5.0; crate sources for
`sherpa-onnx` 2.0.3 (`offline_asr.rs`) and `sherpa-onnx-sys` 2.0.3
(`build.rs`) downloaded to the probe dir; k2-fsa/sherpa-onnx
`rust-api-examples/examples/nemo_parakeet.rs`; Hugging Face API + tree
for `csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8` at
`ed5d7456…` incl. local download + SHA-256 verification; npm registry
`sherpa-onnx-node@2.0.1` / `sherpa-onnx-linux-x64@2.0.1` tarballs for
the glibc-floor comparison. All probe commands and scratch paths in §3.4.

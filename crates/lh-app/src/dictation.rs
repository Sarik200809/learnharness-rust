//! GPUI dictation capture core + batch insert (STT3a).
//!
//! Spec: `spec/spikes/stt3-assessment.md` (§1 backend contract, §3 cpal,
//! §4 batch path, §5 scope). The pure recorder law is
//! [`lh_core::dictation::RecorderMachine`] — this module is only an executor
//! for its effects plus the audio pipeline (downmix → linear resample →
//! 2048-sample s16le frames) the oracle worklet implements
//! (`learnharness/public/worklets/pcm-capture.js:15,28,56-60`).
//!
//! STT3a is batch-first by design: capture → `App::transcribe_batch` →
//! end-append insert (`join_dictation` + `set_value`, composer precedent).
//! Deepgram-engine users are excluded by the batch backend (404) and are
//! refused before the mic opens here; streaming is STT3b. Nothing textual
//! renders during recording (oracle law, finals-only settle).

use std::sync::{Arc, Mutex};

use gpui_kit::*;
use lh_core::dictation::{
    join_dictation, ActiveElsewhere, DictationEngine, PcmAccumulator, RecorderEffect,
    RecorderMachine, RecorderPhase, DICTATION_ACTIVE_ELSEWHERE, DICTATION_MAX_PCM_BYTES,
    DICTATION_SAMPLE_RATE,
};
use serde_json::Value;

use crate::app_view::LearnHarnessApp;

/// Oracle worklet frame size: 2048 samples at 16 kHz (128 ms).
/// parity: learnharness/public/worklets/pcm-capture.js:15 — spec 06 §2.10
pub const DICTATION_FRAME_SAMPLES: usize = 2048;

// ─── honest error strings (oracle) ──────────────────────────────────────────

/// No engine selected and no legacy Deepgram key. TS:
/// `DictationSetupError("Choose a dictation engine in Settings.", "dictation")`
/// (`components/dictation.tsx:260`); refuses before opening the mic
/// (`tests/dictation-flow.test.tsx:258`).
pub const ERR_NO_ENGINE: &str = "Choose a dictation engine in Settings.";
/// Keyless Deepgram setup line. TS: `DICTATION_KEYLESS`
/// (`components/dictation-engines.ts:6`); its click deep-links to Settings
/// (`components/dictation.tsx:336`).
pub const ERR_KEYLESS_DEEPGRAM: &str = "Dictation needs a Deepgram key";
/// cpal device-open failures surface where the browser surfaced
/// `NotAllowedError`/`SecurityError`. TS (`components/dictation.tsx:300-302`).
pub const ERR_MIC_DENIED: &str = "Microphone permission denied";
/// Custom engine without URL/model. TS (`components/dictation-engines.ts:211`).
pub const ERR_CUSTOM_UNCONFIGURED: &str = "Set up the transcription server";
/// STT3a has no oracle string for this: Deepgram streams in STT3b, and the
/// batch backend refuses the engine (404, `lh-server` stt.rs). Honest
/// unavailability is surfaced instead of faking a batch transcription.
pub const ERR_DEEPGRAM_NOT_YET: &str =
    "Deepgram dictation is not available in the desktop app yet.";

// ─── capture seam (assessment §5) ───────────────────────────────────────────

/// Receives finished 16 kHz mono s16le frames plus the frame RMS (meter
/// plumbing lands in STT3c; the value is carried from day one).
pub trait FrameSink: Send {
    fn push_frame(&mut self, pcm16le_16k: &[u8], rms: f32);
}

/// A live microphone source. `start` takes the sink; `stop` flushes the
/// pipeline tail (short final frame, exactly once) and joins the callback.
pub trait AudioCapture: Send {
    fn start(&mut self, sink: Box<dyn FrameSink>) -> Result<(), CaptureError>;
    fn stop(&mut self);
    /// Polled by STT3c lifecycle/UI wiring; kept as part of the seam.
    #[allow(dead_code)]
    fn is_running(&self) -> bool;
}

/// A capture-open failure (no device, permission, unsupported format).
/// The executor maps these to the oracle's permission line
/// ([`ERR_MIC_DENIED`]): on Linux they all arrive as device-open errors,
/// there is no browser `NotAllowedError` to distinguish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureError(pub String);

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CaptureError {}

impl<T: FrameSink + ?Sized> FrameSink for Box<T> {
    fn push_frame(&mut self, pcm16le_16k: &[u8], rms: f32) {
        (**self).push_frame(pcm16le_16k, rms);
    }
}

impl<T: FrameSink> FrameSink for Arc<Mutex<T>> {
    fn push_frame(&mut self, pcm16le_16k: &[u8], rms: f32) {
        let mut guard = self.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_frame(pcm16le_16k, rms);
    }
}

// ─── pure pipeline: downmix → linear resample → 2048 framing ────────────────

/// Mean-of-channels downmix to mono. A trailing partial frame (device
/// quantum not a whole number of frames) is dropped.
pub fn downmix_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    let mut out = Vec::with_capacity(interleaved.len() / channels);
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().sum();
        out.push(sum / channels as f32);
    }
    out
}

/// Streaming linear-interpolation resampler (PORT-PLAN delegated default:
/// "linear resample first, no AEC"; no rubato — assessment §3). Fractional
/// phase and the unconsumed tail carry across callbacks.
#[derive(Debug, Clone)]
pub struct LinearResampler {
    step: f64,
    pending: Vec<f32>,
    /// Fractional read position into `pending` for the next output sample.
    phase: f64,
    flushed: bool,
}

impl LinearResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let step = if in_rate == 0 || out_rate == 0 {
            1.0
        } else {
            f64::from(in_rate) / f64::from(out_rate)
        };
        Self {
            step,
            pending: Vec::new(),
            phase: 0.0,
            flushed: false,
        }
    }

    /// Append input; emit every output whose right interpolation neighbour
    /// is already known. The remainder (and fractional phase) carries over.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.flushed {
            return;
        }
        self.pending.extend_from_slice(input);
        let end = self.pending.len().saturating_sub(1) as f64;
        while self.phase < end {
            let i = self.phase.floor() as usize;
            let frac = (self.phase - i as f64) as f32;
            let a = self.pending[i];
            let b = self.pending[i + 1];
            out.push(a + (b - a) * frac);
            self.phase += self.step;
        }
        // Drop consumed samples, keeping the interpolation anchor at
        // floor(phase). If the phase skipped past the buffered tail
        // (large downsample step), keep only the last sample as anchor.
        let len = self.pending.len();
        if len > 1 {
            let drop_n = (self.phase.floor() as usize).min(len - 1);
            if drop_n > 0 {
                self.pending.drain(..drop_n);
                self.phase -= drop_n as f64;
            }
        }
    }

    /// Emit the tail, holding the last sample as the virtual right
    /// neighbour. Idempotent: a second flush emits nothing.
    /// parity: learnharness/tests/dictation-pcm-worklet.test.ts:6 — the
    /// short final frame flushes exactly once.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if self.flushed {
            return;
        }
        self.flushed = true;
        let len = self.pending.len();
        if len == 0 {
            return;
        }
        let limit = len as f64;
        while self.phase < limit {
            let i = self.phase.floor() as usize;
            let frac = (self.phase - i as f64) as f32;
            let a = self.pending[i.min(len - 1)];
            let b = self.pending[(i + 1).min(len - 1)];
            out.push(a + (b - a) * frac);
            self.phase += self.step;
            if self.step <= 0.0 {
                break;
            }
        }
        self.pending.clear();
    }
}

/// One Float32 frame -> s16le bytes via the worklet-exact conversion in
/// lh-core (`PcmAccumulator::push_frame`, clamp + 0x8000/0x7fff scaling,
/// truncation toward zero). A scratch accumulator keeps the 10-minute cap
/// out of per-frame conversion.
fn frame_to_s16le(samples: &[f32]) -> Vec<u8> {
    let mut acc = PcmAccumulator::new();
    acc.push_frame(samples);
    acc.buf
}

fn frame_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean_sq: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    mean_sq.sqrt()
}

/// Device-chunk → sink-frames pipeline shared by the cpal callback and the
/// scripted test capture, so tests exercise the production path.
#[derive(Debug)]
pub struct CapturePipeline {
    channels: usize,
    resampler: LinearResampler,
    /// Mono 16 kHz samples not yet emitted as a frame.
    carry: Vec<f32>,
    flushed: bool,
}

impl CapturePipeline {
    pub fn new(channels: usize, in_rate: u32) -> Self {
        Self {
            channels: channels.max(1),
            resampler: LinearResampler::new(in_rate, DICTATION_SAMPLE_RATE),
            carry: Vec::new(),
            flushed: false,
        }
    }

    /// One device quantum (interleaved samples at the device rate/format
    /// count) → downmix → resample → emit every full 2048 frame.
    pub fn push_interleaved(&mut self, interleaved: &[f32], sink: &mut dyn FrameSink) {
        if self.flushed {
            return;
        }
        let mono = downmix_mono(interleaved, self.channels);
        let mut out = Vec::new();
        self.resampler.push(&mono, &mut out);
        self.carry.extend(out);
        self.drain_full_frames(sink);
    }

    /// Flush resampler tail, emit remaining full frames, then the short
    /// final frame exactly once. A second flush is a no-op.
    /// parity: learnharness/tests/dictation-pcm-worklet.test.ts:6 — spec 06 §2.10
    pub fn flush(&mut self, sink: &mut dyn FrameSink) {
        if self.flushed {
            return;
        }
        self.flushed = true;
        let mut out = Vec::new();
        self.resampler.flush(&mut out);
        self.carry.extend(out);
        self.drain_full_frames(sink);
        if !self.carry.is_empty() {
            let tail = std::mem::take(&mut self.carry);
            emit_frame(&tail, sink);
        }
    }

    fn drain_full_frames(&mut self, sink: &mut dyn FrameSink) {
        while self.carry.len() >= DICTATION_FRAME_SAMPLES {
            let frame: Vec<f32> = self.carry.drain(..DICTATION_FRAME_SAMPLES).collect();
            emit_frame(&frame, sink);
        }
    }
}

fn emit_frame(samples: &[f32], sink: &mut dyn FrameSink) {
    let rms = frame_rms(samples);
    let bytes = frame_to_s16le(samples);
    sink.push_frame(&bytes, rms);
}

// ─── batch sink ─────────────────────────────────────────────────────────────

/// Accumulates one recording's PCM bytes for `App::transcribe_batch`,
/// truncating at the ten-minute cap exactly like the oracle batch session
/// (`components/dictation-engines.ts:164-170` slices the frame to the
/// remaining samples and fires `limit` at the cap).
/// parity: learnharness/components/dictation-engines.ts:164-170 — spec 06 §2.10
#[derive(Debug, Default)]
pub struct BatchSink {
    pcm: Vec<u8>,
    last_rms: f32,
    frames: usize,
}

impl BatchSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn limit_hit(&self) -> bool {
        self.pcm.len() >= DICTATION_MAX_PCM_BYTES
    }

    /// Latest frame RMS; read by the STT3c meter tick.
    #[allow(dead_code)]
    pub fn last_rms(&self) -> f32 {
        self.last_rms
    }

    pub fn take_pcm(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pcm)
    }
}

impl FrameSink for BatchSink {
    fn push_frame(&mut self, pcm16le_16k: &[u8], rms: f32) {
        self.last_rms = rms;
        self.frames += 1;
        let remaining = DICTATION_MAX_PCM_BYTES.saturating_sub(self.pcm.len());
        let take = remaining.min(pcm16le_16k.len());
        self.pcm.extend_from_slice(&pcm16le_16k[..take]);
    }
}

// ─── production capture: cpal ───────────────────────────────────────────────

trait ToF32: Copy {
    fn to_f32(self) -> f32;
}

impl ToF32 for f32 {
    fn to_f32(self) -> f32 {
        self
    }
}

impl ToF32 for i16 {
    fn to_f32(self) -> f32 {
        f32::from(self) / 32768.0
    }
}

impl ToF32 for u16 {
    fn to_f32(self) -> f32 {
        (f32::from(self) - 32768.0) / 32768.0
    }
}

struct SharedCapture {
    pipeline: CapturePipeline,
    sink: Option<Box<dyn FrameSink>>,
}

/// Microphone capture over cpal: default input device, preferring a
/// 16 kHz mono config when the device offers one and otherwise the native
/// config (many devices reject non-native rates) with downmix + linear
/// resample in the pipeline. No AEC/NS/AGC — recorded risk, accepted by
/// the PORT-PLAN delegated default (assessment §3).
pub struct CpalCapture {
    stream: Option<cpal::Stream>,
    shared: Arc<Mutex<SharedCapture>>,
    running: bool,
}

impl CpalCapture {
    pub fn new() -> Self {
        Self {
            stream: None,
            shared: Arc::new(Mutex::new(SharedCapture {
                pipeline: CapturePipeline::new(1, DICTATION_SAMPLE_RATE),
                sink: None,
            })),
            running: false,
        }
    }
}

impl Default for CpalCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioCapture for CpalCapture {
    fn start(&mut self, sink: Box<dyn FrameSink>) -> Result<(), CaptureError> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        if self.running {
            return Ok(());
        }
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| CaptureError("no input device".to_string()))?;
        let native = device
            .default_input_config()
            .map_err(|e| CaptureError(e.to_string()))?;

        // Prefer an offered 16 kHz mono config; fall back to native.
        let mut chosen: Option<(cpal::StreamConfig, cpal::SampleFormat)> = None;
        if let Ok(supported) = device.supported_input_configs() {
            for cfg in supported {
                if cfg.min_sample_rate() <= DICTATION_SAMPLE_RATE
                    && DICTATION_SAMPLE_RATE <= cfg.max_sample_rate()
                {
                    chosen = Some((
                        cpal::StreamConfig {
                            channels: 1,
                            sample_rate: DICTATION_SAMPLE_RATE,
                            buffer_size: cpal::BufferSize::Default,
                        },
                        cfg.sample_format(),
                    ));
                    break;
                }
            }
        }
        let (config, format) = chosen.unwrap_or_else(|| (native.config(), native.sample_format()));

        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.pipeline = CapturePipeline::new(config.channels as usize, config.sample_rate);
            guard.sink = Some(sink);
        }

        let shared_data = self.shared.clone();
        let err_fn = |err: cpal::Error| {
            tracing::warn!(error = %err, "dictation capture stream error");
        };
        macro_rules! build_typed {
            ($t:ty, $shared:expr, $err_fn:expr) => {
                device.build_input_stream(
                    config.clone(),
                    move |data: &[$t], _: &cpal::InputCallbackInfo| {
                        let mut f32s = Vec::with_capacity(data.len());
                        for &s in data {
                            f32s.push(s.to_f32());
                        }
                        if let Ok(mut guard) = $shared.lock() {
                            let SharedCapture { pipeline, sink } = &mut *guard;
                            if let Some(sink) = sink.as_mut() {
                                pipeline.push_interleaved(&f32s, sink.as_mut());
                            }
                        }
                    },
                    $err_fn,
                    None,
                )
            };
        }
        let stream = match format {
            cpal::SampleFormat::F32 => {
                build_typed!(f32, Arc::clone(&shared_data), err_fn)
            }
            cpal::SampleFormat::I16 => {
                build_typed!(i16, Arc::clone(&shared_data), err_fn)
            }
            cpal::SampleFormat::U16 => {
                build_typed!(u16, Arc::clone(&shared_data), err_fn)
            }
            other => {
                return Err(CaptureError(format!(
                    "unsupported capture sample format {other:?}"
                )));
            }
        }
        .map_err(|e| CaptureError(e.to_string()))?;
        stream.play().map_err(|e| CaptureError(e.to_string()))?;
        self.stream = Some(stream);
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) {
        // Dropping the stream stops/joins the callback thread first, so no
        // chunk can land after the flush.
        self.stream = None;
        self.running = false;
        if let Ok(mut guard) = self.shared.lock() {
            let SharedCapture { pipeline, sink } = &mut *guard;
            if let Some(sink) = sink.as_mut() {
                pipeline.flush(sink.as_mut());
            }
        }
    }

    fn is_running(&self) -> bool {
        self.running && self.stream.is_some()
    }
}

// ─── recording-time snapshot + pre-mic refusals ─────────────────────────────

/// The recording-time dictation configuration, captured fresh at
/// record-start (oracle `confirmRecordingConfig`,
/// `components/dictation-preference.ts:108-113`): the resolved engine plus
/// every field the batch stale-check reads. Built GPUI-side by the bridge
/// from `App::settings_record()` + `App::dictation_engine()` — the
/// in-process equivalent of the oracle's `x-dictation-config` header
/// (`components/dictation-engines.ts:184-185`).
#[derive(Debug, Clone, PartialEq)]
pub struct RecordingSnapshot {
    pub engine: Option<DictationEngine>,
    pub language: String,
    pub custom_base_url: String,
    pub custom_model: String,
    pub groq_model: String,
    pub deepgram_key_present: bool,
    pub keys_present: Vec<String>,
}

impl RecordingSnapshot {
    /// The `transcribe_batch` config value (wire shape of TS
    /// `recordingConfig`, `src/server/batch-stt.ts:20-31`). `None` when no
    /// engine is resolved — that state refuses before the mic instead.
    pub fn config_value(&self) -> Option<Value> {
        let engine = self.engine?;
        Some(serde_json::json!({
            "engine": engine.id(),
            "language": self.language,
            "customBaseUrl": self.custom_base_url,
            "customModel": self.custom_model,
            "groqModel": self.groq_model,
        }))
    }

    pub fn engine_id(&self) -> Option<&'static str> {
        self.engine.map(|e| e.id())
    }
}

/// A pre-mic refusal: the run never starts, the capture never opens.
/// `setup` marks the click-opens-Settings class (oracle `DictationSetupError`
/// / keyless line, `components/dictation.tsx:336`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationRefusal {
    pub message: String,
    pub setup: bool,
}

/// Refuse missing setup before opening the mic, mirroring
/// `startDictationSession` (`components/dictation-engines.ts:198-218`):
/// no engine, keyless Deepgram, unconfigured custom, missing cloud key —
/// and, STT3a-only, Deepgram itself (streaming is STT3b; the batch
/// backend 404s it) and Parakeet (backend honestly unavailable until
/// STT4, message from the backend constant).
fn pre_mic_refusal(snapshot: &RecordingSnapshot) -> Option<DictationRefusal> {
    let setup = |message: &str| {
        Some(DictationRefusal {
            message: message.to_string(),
            setup: true,
        })
    };
    match snapshot.engine {
        None => setup(ERR_NO_ENGINE),
        Some(DictationEngine::Deepgram) => {
            if snapshot.deepgram_key_present {
                setup(ERR_DEEPGRAM_NOT_YET)
            } else {
                setup(ERR_KEYLESS_DEEPGRAM)
            }
        }
        Some(DictationEngine::Parakeet) => setup(lh_server::stt::PARAKEET_UNAVAILABLE_MESSAGE),
        Some(DictationEngine::Custom) => {
            if snapshot.custom_base_url.is_empty() || snapshot.custom_model.is_empty() {
                setup(ERR_CUSTOM_UNCONFIGURED)
            } else {
                None
            }
        }
        Some(DictationEngine::Openai) => {
            if snapshot.keys_present.iter().any(|k| k == "OPENAI_API_KEY") {
                None
            } else {
                setup("Dictation needs an OpenAI API key")
            }
        }
        Some(DictationEngine::Groq) => {
            if snapshot.keys_present.iter().any(|k| k == "GROQ_API_KEY") {
                None
            } else {
                setup("Dictation needs a Groq API key")
            }
        }
    }
}

// ─── executor: RecorderMachine + capture + batch job ────────────────────────

/// One finished recording ready for `App::transcribe_batch`.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchJob {
    pub generation: u64,
    pub engine_id: String,
    pub config: Value,
    pub pcm: Vec<u8>,
}

/// STT3a executor for [`RecorderMachine`] effects over the batch path.
/// Single destination (the composer, machine id `"main"`) in STT3a;
/// question/side destinations arrive with STT3b/3c (assessment §2.3).
/// The machine owns transition law; this struct owns the capture, the PCM
/// sink, and the recording-time snapshot.
pub struct DictationExecutor {
    machine: RecorderMachine,
    capture: Option<Box<dyn AudioCapture>>,
    sink: Option<Arc<Mutex<BatchSink>>>,
    snapshot: Option<RecordingSnapshot>,
    setup_error: bool,
    /// A batch job is in flight (phase `Stopping` awaiting settle).
    in_flight: bool,
}

impl Default for DictationExecutor {
    fn default() -> Self {
        Self::new()
    }
}

fn sink_last_rms(sink: &Option<Arc<Mutex<BatchSink>>>) -> f32 {
    match sink {
        Some(s) => match s.lock() {
            Ok(g) => g.last_rms(),
            Err(e) => e.into_inner().last_rms(),
        },
        None => 0.0,
    }
}

fn sink_limit_hit(sink: &Option<Arc<Mutex<BatchSink>>>) -> bool {
    match sink {
        Some(s) => match s.lock() {
            Ok(g) => g.limit_hit(),
            Err(e) => e.into_inner().limit_hit(),
        },
        None => false,
    }
}

fn take_sink_pcm(sink: Option<Arc<Mutex<BatchSink>>>) -> Vec<u8> {
    match sink {
        Some(s) => match s.lock() {
            Ok(mut g) => g.take_pcm(),
            Err(e) => e.into_inner().take_pcm(),
        },
        None => Vec::new(),
    }
}

impl DictationExecutor {
    pub fn new() -> Self {
        Self {
            machine: RecorderMachine::new(),
            capture: None,
            sink: None,
            snapshot: None,
            setup_error: false,
            in_flight: false,
        }
    }

    pub fn phase(&self) -> RecorderPhase {
        self.machine.phase
    }

    pub fn error(&self) -> Option<&str> {
        self.machine.error.as_deref()
    }

    pub fn error_is_setup(&self) -> bool {
        self.setup_error
    }

    pub fn clear_error(&mut self) {
        self.machine.clear_error();
        self.setup_error = false;
    }

    /// Last frame RMS from the live sink (STT3c meter input).
    #[allow(dead_code)]
    pub fn last_rms(&self) -> f32 {
        sink_last_rms(&self.sink)
    }

    /// Idle → capture live. Pre-mic refusals and capture-open failures
    /// settle back to idle with `error` set; the capture is never opened
    /// on refusal (`tests/dictation-flow.test.tsx:258`).
    pub fn start(
        &mut self,
        snapshot: RecordingSnapshot,
        mut capture: Box<dyn AudioCapture>,
    ) -> Result<u64, DictationRefusal> {
        if self.machine.phase != RecorderPhase::Idle {
            return Ok(self.machine.generation);
        }
        if let Some(refusal) = pre_mic_refusal(&snapshot) {
            self.machine.error = Some(refusal.message.clone());
            self.setup_error = refusal.setup;
            return Err(refusal);
        }
        let Some(engine) = snapshot.engine else {
            let refusal = DictationRefusal {
                message: ERR_NO_ENGINE.to_string(),
                setup: true,
            };
            self.machine.error = Some(refusal.message.clone());
            self.setup_error = true;
            return Err(refusal);
        };
        let (gen, _effects) = match self.machine.start("main", engine) {
            Ok(pair) => pair,
            Err(ActiveElsewhere) => {
                let refusal = DictationRefusal {
                    message: DICTATION_ACTIVE_ELSEWHERE.to_string(),
                    setup: false,
                };
                self.machine.error = Some(refusal.message.clone());
                return Err(refusal);
            }
        };
        let sink = Arc::new(Mutex::new(BatchSink::new()));
        match capture.start(Box::new(Arc::clone(&sink))) {
            Ok(()) => {
                self.capture = Some(capture);
                self.sink = Some(sink);
                self.snapshot = Some(snapshot);
                self.setup_error = false;
                self.in_flight = false;
                // Batch sessions are ready the moment capture is live
                // (oracle `batchSession.connect = events.ready`).
                self.machine.on_ready(gen);
                Ok(gen)
            }
            Err(_) => {
                // All open failures map to the oracle permission line.
                self.machine.on_session_error(gen, "", ERR_MIC_DENIED);
                Err(DictationRefusal {
                    message: ERR_MIC_DENIED.to_string(),
                    setup: false,
                })
            }
        }
    }

    /// Stop capture and produce the batch job. Idempotent: a second stop
    /// while the job is in flight is a no-op (oracle toggle during
    /// `stopping` does nothing, `components/dictation.tsx:322-325`).
    /// An empty recording settles `Ok("")` with no upload, exactly like
    /// the oracle batch session (`dictation-engines.ts:181`).
    pub fn stop(&mut self) -> Option<BatchJob> {
        if self.in_flight || self.machine.phase == RecorderPhase::Idle {
            return None;
        }
        let gen = self.machine.generation;
        self.machine.stop(gen);
        if let Some(mut capture) = self.capture.take() {
            capture.stop();
        }
        let pcm = take_sink_pcm(self.sink.take());
        let snapshot = self.snapshot.take();
        if pcm.is_empty() {
            self.machine.on_session_result(gen, "");
            return None;
        }
        let (Some(engine_id), Some(config)) = (
            snapshot.as_ref().and_then(|s| s.engine_id()),
            snapshot.as_ref().and_then(|s| s.config_value()),
        ) else {
            self.machine.on_session_result(gen, "");
            return None;
        };
        self.in_flight = true;
        Some(BatchJob {
            generation: gen,
            engine_id: engine_id.to_string(),
            config,
            pcm,
        })
    }

    /// Ten-minute cap observation (oracle `limit` event stops the run,
    /// `dictation-engines.ts:169`). STT3a polls at start/stop boundaries;
    /// the STT3c meter tick polls continuously.
    pub fn poll_limit(&mut self) -> Option<BatchJob> {
        let hit = sink_limit_hit(&self.sink);
        if hit
            && matches!(
                self.machine.phase,
                RecorderPhase::Connecting | RecorderPhase::Recording
            )
        {
            self.machine.on_limit(self.machine.generation);
            // on_limit already transitioned to Stopping via stop(); run
            // the same drain as stop() without re-entering the machine.
            if let Some(mut capture) = self.capture.take() {
                capture.stop();
            }
            let pcm = take_sink_pcm(self.sink.take());
            let snapshot = self.snapshot.take();
            if pcm.is_empty() {
                self.machine.on_session_result(self.machine.generation, "");
                return None;
            }
            let engine_id = snapshot.as_ref().and_then(|s| s.engine_id())?;
            let config = snapshot.as_ref().and_then(|s| s.config_value())?;
            self.in_flight = true;
            return Some(BatchJob {
                generation: self.machine.generation,
                engine_id: engine_id.to_string(),
                config,
                pcm,
            });
        }
        None
    }

    /// Cancel from any active phase: capture stops, PCM is discarded, the
    /// generation bumps so a late batch settle appends nothing.
    /// parity: learnharness/tests/dictation-flow.test.tsx:191 — spec 06 §2.10
    pub fn cancel(&mut self) {
        if self.machine.phase == RecorderPhase::Idle {
            return;
        }
        let gen = self.machine.generation;
        self.machine.cancel(gen);
        if let Some(mut capture) = self.capture.take() {
            capture.stop();
        }
        self.sink = None;
        self.snapshot = None;
        self.in_flight = false;
        self.setup_error = false;
    }

    /// A batch settle landed: fold through the machine (stale generations
    /// are ignored completely) and hand the effects to the caller.
    /// parity: learnharness/tests/dictation-flow.test.tsx:204 — a failed
    /// batch is a visible error, never a successful empty transcript.
    pub fn on_batch_settled(
        &mut self,
        gen: u64,
        result: Result<String, String>,
    ) -> Vec<RecorderEffect> {
        if gen == self.machine.generation {
            self.in_flight = false;
        }
        match result {
            Ok(text) => self.machine.on_session_result(gen, &text),
            Err(message) => {
                self.setup_error = false;
                self.machine.on_session_error(gen, "", &message)
            }
        }
    }
}

// ─── GPUI wiring (composer toggle + end-append insert) ──────────────────────

impl LearnHarnessApp {
    /// The stats-bar Dictate slot toggle (STT3a batch scope):
    /// idle → snapshot settings fresh, refuse missing setup before the
    /// mic, start capture; recording → stop, transcribe, insert at settle;
    /// stopping → no-op. A setup-error label clicks through to Settings
    /// Providers (the dictation settings row itself is inert in GPUI —
    /// assessment blocker 6), mirroring the oracle keyless deep-link.
    pub fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.dictation.phase() {
            RecorderPhase::Idle => {
                if self.dictation.error_is_setup() {
                    self.dictation.clear_error();
                    self.open_settings_section(
                        crate::settings::SettingsSection::Providers,
                        window,
                        cx,
                    );
                    return;
                }
                let Some(snapshot) = self.bridge.dictation_snapshot() else {
                    self.action_error = Some("Backend is still starting…".into());
                    cx.notify();
                    return;
                };
                match self.dictation.start(snapshot, Box::new(CpalCapture::new())) {
                    Ok(_) => {
                        if let Some(job) = self.dictation.poll_limit() {
                            self.dispatch_batch_job(job);
                        }
                    }
                    Err(refusal) => {
                        self.action_error = Some(refusal.message);
                    }
                }
                cx.notify();
            }
            RecorderPhase::Connecting | RecorderPhase::Recording => {
                if let Some(job) = self.dictation.stop() {
                    self.dispatch_batch_job(job);
                }
                cx.notify();
            }
            // Oracle toggle during stopping does nothing.
            RecorderPhase::Stopping => {}
        }
    }

    fn dispatch_batch_job(&mut self, job: BatchJob) {
        self.bridge
            .transcribe_batch(job.generation, job.engine_id, job.config, job.pcm);
    }

    /// Cancel dictation without appending (Esc lands in STT3c; navigation
    /// cancels today via the executor directly — oracle: navigation
    /// cancels without appending elsewhere, spec 06 §2.10).
    #[allow(dead_code)]
    pub fn cancel_dictation(&mut self, cx: &mut Context<Self>) {
        self.dictation.cancel();
        cx.notify();
    }

    /// Batch settle → machine effects → end-append insert into the
    /// composer (`join_dictation` + `set_value`; read-modify-write at
    /// settle time, never a stale mirror).
    /// parity: learnharness/components/chat.tsx:972 — spec 06 §2.10
    pub(crate) fn handle_dictation_settled(
        &mut self,
        generation: u64,
        result: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let effects = self.dictation.on_batch_settled(generation, result);
        for effect in effects {
            if let RecorderEffect::AppendText { text, .. } = effect {
                let current = self.composer_input.read(cx).value().to_string();
                let joined = join_dictation(&current, &text);
                self.composer_input.update(cx, |input, cx| {
                    input.set_value(joined, window, cx);
                });
                self.composer_input.focus_handle(cx).focus(window, cx);
            }
        }
        if let Some(message) = self.dictation.error().map(str::to_string) {
            self.action_error = Some(message);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    // Targeted imports only: `use super::*` would re-export gpui-kit's
    // `test` proc-macro over the builtin #[test] (recursion-limit error).
    use super::{
        downmix_mono, pre_mic_refusal, AudioCapture, BatchSink, CaptureError, CapturePipeline,
        DictationExecutor, FrameSink, LinearResampler, RecordingSnapshot, ERR_CUSTOM_UNCONFIGURED,
        ERR_DEEPGRAM_NOT_YET, ERR_KEYLESS_DEEPGRAM, ERR_MIC_DENIED, ERR_NO_ENGINE,
    };
    use lh_core::dictation::{
        join_dictation, DictationEngine, RecorderEffect, RecorderPhase, DICTATION_MAX_PCM_BYTES,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Deterministic test capture: replays scripted device chunks through
    /// the production pipeline into the sink, all at `start` (test pace).
    /// parity: learnharness/tests/dictation-flow.test.tsx:194 — spec 06 §2.10
    struct ScriptedCapture {
        pipeline: CapturePipeline,
        chunks: Vec<Vec<f32>>,
        sink: Option<Box<dyn FrameSink>>,
        running: bool,
        starts: Arc<AtomicUsize>,
    }

    impl ScriptedCapture {
        fn new(channels: usize, in_rate: u32, chunks: Vec<Vec<f32>>) -> Self {
            Self::with_probe(channels, in_rate, chunks, Arc::new(AtomicUsize::new(0)))
        }

        fn with_probe(
            channels: usize,
            in_rate: u32,
            chunks: Vec<Vec<f32>>,
            starts: Arc<AtomicUsize>,
        ) -> Self {
            Self {
                pipeline: CapturePipeline::new(channels, in_rate),
                chunks,
                sink: None,
                running: false,
                starts,
            }
        }
    }

    impl AudioCapture for ScriptedCapture {
        fn start(&mut self, sink: Box<dyn FrameSink>) -> Result<(), CaptureError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.sink = Some(sink);
            self.running = true;
            let chunks = std::mem::take(&mut self.chunks);
            if let Some(sink) = self.sink.as_mut() {
                for chunk in &chunks {
                    self.pipeline.push_interleaved(chunk, sink.as_mut());
                }
            }
            Ok(())
        }

        fn stop(&mut self) {
            if let Some(sink) = self.sink.as_mut() {
                self.pipeline.flush(sink.as_mut());
            }
            self.running = false;
        }

        fn is_running(&self) -> bool {
            self.running
        }
    }

    struct FailingCapture;

    impl AudioCapture for FailingCapture {
        fn start(&mut self, _sink: Box<dyn FrameSink>) -> Result<(), CaptureError> {
            Err(CaptureError("device busy".to_string()))
        }

        fn stop(&mut self) {}

        fn is_running(&self) -> bool {
            false
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        frames: Vec<Vec<u8>>,
        rms: Vec<f32>,
    }

    impl FrameSink for RecordingSink {
        fn push_frame(&mut self, pcm16le_16k: &[u8], rms: f32) {
            self.frames.push(pcm16le_16k.to_vec());
            self.rms.push(rms);
        }
    }

    fn groq_snapshot() -> RecordingSnapshot {
        RecordingSnapshot {
            engine: Some(DictationEngine::Groq),
            language: "en".into(),
            custom_base_url: String::new(),
            custom_model: String::new(),
            groq_model: "whisper-large-v3-turbo".into(),
            deepgram_key_present: false,
            keys_present: vec!["GROQ_API_KEY".into()],
        }
    }

    fn sine(rate: u32, freq: f64, seconds: f64, amp: f32) -> Vec<f32> {
        let n = (rate as f64 * seconds) as usize;
        (0..n)
            .map(|i| {
                amp * ((2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32)
            })
            .collect()
    }

    // parity: learnharness/tests/dictation-pcm-worklet.test.ts:6 — spec 06 §2.10
    #[test]
    fn frame_slicing_at_2048_and_short_final_flush_once() {
        let mut pipeline = CapturePipeline::new(1, 16000);
        let mut sink = RecordingSink::default();
        pipeline.push_interleaved(&vec![0.5f32; 5000], &mut sink);
        assert_eq!(sink.frames.len(), 2);
        assert_eq!(sink.frames[0].len(), 4096);
        assert_eq!(sink.frames[1].len(), 4096);
        pipeline.flush(&mut sink);
        assert_eq!(sink.frames.len(), 3);
        assert_eq!(sink.frames[2].len(), 904 * 2);
        // Second flush is a no-op: the short frame went out exactly once.
        pipeline.flush(&mut sink);
        assert_eq!(sink.frames.len(), 3);
    }

    // parity: learnharness/tests/dictation-pcm-worklet.test.ts:31-32 — spec 06 §2.10
    #[test]
    fn worklet_exact_conversion_values() {
        let mut pipeline = CapturePipeline::new(1, 16000);
        let mut sink = RecordingSink::default();
        pipeline.push_interleaved(&[-1.0, 0.0, 1.0, 0.5], &mut sink);
        pipeline.flush(&mut sink);
        assert_eq!(sink.frames.len(), 1);
        let samples: Vec<i16> = sink.frames[0]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(samples, vec![-32768, 0, 32767, 16383]);
    }

    // parity: learnharness/public/worklets/pcm-capture.js:15 — spec 06 §2.10
    #[test]
    fn resample_48k_to_16k_dc_exact_count_and_value() {
        let mut r = LinearResampler::new(48000, 16000);
        let mut out = Vec::new();
        r.push(&vec![0.5f32; 4800], &mut out);
        r.flush(&mut out);
        assert_eq!(out.len(), 1600);
        assert!(out.iter().all(|&v| (v - 0.5).abs() < 1e-6));
    }

    #[test]
    fn resample_48k_sine_tracks_ideal_and_phase_carries_across_chunks() {
        let input = sine(48000, 440.0, 1.0, 0.8);
        let mut whole = LinearResampler::new(48000, 16000);
        let mut a = Vec::new();
        whole.push(&input, &mut a);
        whole.flush(&mut a);
        assert!(a.len() == 16000 || a.len() == 16001, "len {}", a.len());

        // Chunked feeding must produce bit-identical output (phase carry).
        let mut chunked = LinearResampler::new(48000, 16000);
        let mut b = Vec::new();
        for chunk in input.chunks(733) {
            chunked.push(chunk, &mut b);
        }
        chunked.flush(&mut b);
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(&b).all(|(x, y)| x == y));

        // Linear interpolation of a 440 Hz sine sampled at 48 kHz tracks
        // the ideal 16 kHz sine closely.
        let mut max_err = 0.0f32;
        for (i, &v) in a.iter().enumerate() {
            let ideal =
                0.8 * ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 16000.0).sin() as f32);
            max_err = max_err.max((v - ideal).abs());
        }
        assert!(max_err < 0.01, "max_err {max_err}");
    }

    #[test]
    fn resample_step_signal_lands_on_transition() {
        let mut input = vec![-0.5f32; 2400];
        input.extend(vec![0.5f32; 2400]);
        let mut r = LinearResampler::new(48000, 16000);
        let mut out = Vec::new();
        r.push(&input, &mut out);
        r.flush(&mut out);
        assert_eq!(out.len(), 1600);
        // Output 800 corresponds to input position 2400 (the step edge).
        assert!((out[799] + 0.5).abs() < 1e-6, "pre-edge {}", out[799]);
        assert!((out[800] - 0.5).abs() < 1e-6, "at-edge {}", out[800]);
        assert!(out[801] == 0.5);
    }

    // parity: learnharness/components/dictation.tsx:272 (channelCount:1) — spec 06 §2.10
    #[test]
    fn downmix_stereo_and_multichannel_mean() {
        assert_eq!(downmix_mono(&[1.0, -1.0, 0.8, 0.4], 2), vec![0.0, 0.6]);
        assert_eq!(downmix_mono(&[0.25, 0.5], 1), vec![0.25, 0.5]);
        assert_eq!(
            downmix_mono(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3),
            vec![2.0, 5.0]
        );
        // Trailing partial frame dropped.
        assert_eq!(downmix_mono(&[1.0, 1.0, 9.0], 2), vec![1.0]);
    }

    #[test]
    fn stereo_48k_pipeline_produces_16k_mono_frames() {
        // 48 kHz stereo sine, 0.5 s: L=+sine, R=-sine would cancel; use
        // L=sine, R=sine/2 so the mean is 0.75*sine worth of signal.
        let mono = sine(48000, 440.0, 0.5, 0.8);
        let mut interleaved = Vec::with_capacity(mono.len() * 2);
        for &s in &mono {
            interleaved.push(s);
            interleaved.push(s / 2.0);
        }
        let mut pipeline = CapturePipeline::new(2, 48000);
        let mut sink = RecordingSink::default();
        pipeline.push_interleaved(&interleaved, &mut sink);
        pipeline.flush(&mut sink);
        let total_samples: usize = sink.frames.iter().map(|f| f.len() / 2).sum();
        assert!(
            total_samples == 8000 || total_samples == 8001,
            "{total_samples}"
        );
        assert!(sink.frames.iter().all(|f| f.len() % 2 == 0));
        // First full 128 ms frame: mean-of-channels sine RMS ≈ 0.75·0.8/√2.
        // (The short tail frame's RMS legitimately varies with phase.)
        assert!(
            sink.rms[0] > 0.3 && sink.rms[0] < 0.6,
            "rms {}",
            sink.rms[0]
        );
        assert!(sink.rms.iter().all(|r| *r >= 0.0 && *r < 0.8));
    }

    // parity: learnharness/tests/dictation-flow.test.tsx:258 — spec 06 §2.10
    #[test]
    fn pre_mic_refusals_match_oracle_setup_lines() {
        let base = groq_snapshot();
        let cases: Vec<(RecordingSnapshot, &str)> = {
            let mut no_engine = base.clone();
            no_engine.engine = None;
            let mut deepgram_keyless = base.clone();
            deepgram_keyless.engine = Some(DictationEngine::Deepgram);
            let mut deepgram_keyed = deepgram_keyless.clone();
            deepgram_keyed.deepgram_key_present = true;
            let mut parakeet = base.clone();
            parakeet.engine = Some(DictationEngine::Parakeet);
            let mut custom_empty = base.clone();
            custom_empty.engine = Some(DictationEngine::Custom);
            let mut openai_keyless = base.clone();
            openai_keyless.engine = Some(DictationEngine::Openai);
            openai_keyless.keys_present = vec![];
            let mut groq_keyless = base.clone();
            groq_keyless.keys_present = vec![];
            vec![
                (no_engine, ERR_NO_ENGINE),
                (deepgram_keyless, ERR_KEYLESS_DEEPGRAM),
                (deepgram_keyed, ERR_DEEPGRAM_NOT_YET),
                (parakeet, lh_server::stt::PARAKEET_UNAVAILABLE_MESSAGE),
                (custom_empty, ERR_CUSTOM_UNCONFIGURED),
                (openai_keyless, "Dictation needs an OpenAI API key"),
                (groq_keyless, "Dictation needs a Groq API key"),
            ]
        };
        for (snap, expected) in cases {
            let starts = Arc::new(AtomicUsize::new(0));
            let mut exec = DictationExecutor::new();
            let capture =
                ScriptedCapture::with_probe(1, 16000, vec![vec![0.0; 16]], Arc::clone(&starts));
            let refusal = exec
                .start(snap, Box::new(capture))
                .expect_err("must refuse before the mic");
            assert_eq!(refusal.message, expected);
            assert!(refusal.setup);
            assert_eq!(exec.error(), Some(expected));
            assert_eq!(exec.phase(), RecorderPhase::Idle);
            assert_eq!(
                starts.load(Ordering::SeqCst),
                0,
                "capture must never open on refusal"
            );
        }
        // Configured groq passes the gate.
        assert!(pre_mic_refusal(&groq_snapshot()).is_none());
    }

    #[test]
    fn capture_open_failure_maps_to_permission_denied_and_idles() {
        let mut exec = DictationExecutor::new();
        let refusal = exec
            .start(groq_snapshot(), Box::new(FailingCapture))
            .expect_err("open failure");
        assert_eq!(refusal.message, ERR_MIC_DENIED);
        assert!(!refusal.setup);
        assert_eq!(exec.phase(), RecorderPhase::Idle);
        assert_eq!(exec.error(), Some(ERR_MIC_DENIED));
    }

    // parity: learnharness/tests/dictation-flow.test.tsx:191 — spec 06 §2.10
    #[test]
    fn cancel_mid_capture_discards_and_late_settle_is_ignored() {
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            )
            .expect("start");
        assert_eq!(exec.phase(), RecorderPhase::Recording);
        exec.cancel();
        assert_eq!(exec.phase(), RecorderPhase::Idle);
        assert!(exec.stop().is_none(), "cancelled run produces no job");
        // Late batch text for the cancelled generation appends nothing.
        let effects = exec.on_batch_settled(gen, Ok("late".into()));
        assert!(effects.is_empty(), "{effects:?}");
    }

    // parity: learnharness/tests/dictation-flow.test.tsx:204 — spec 06 §2.10
    #[test]
    fn batch_error_surfaces_message_without_append() {
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            )
            .expect("start");
        let job = exec.stop().expect("job");
        assert_eq!(job.generation, gen);
        assert_eq!(exec.phase(), RecorderPhase::Stopping);
        let effects = exec.on_batch_settled(gen, Err("Transcription failed".into()));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, RecorderEffect::AppendText { .. })),
            "{effects:?}"
        );
        assert_eq!(exec.error(), Some("Transcription failed"));
        assert_eq!(exec.phase(), RecorderPhase::Idle);
    }

    #[test]
    fn successful_batch_appends_once_and_toggle_while_stopping_is_noop() {
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            )
            .expect("start");
        let job = exec.stop().expect("job");
        assert_eq!(job.engine_id, "groq");
        assert_eq!(job.config["engine"], "groq");
        assert_eq!(job.config["groqModel"], "whisper-large-v3-turbo");
        assert!(!job.pcm.is_empty() && job.pcm.len() % 2 == 0);
        // Second stop / toggle while stopping: no-op, still one job.
        assert!(exec.stop().is_none());
        let toggle_fx = exec
            .machine
            .toggle("main", DictationEngine::Groq)
            .expect("toggle");
        assert!(toggle_fx.is_empty(), "{toggle_fx:?}");
        assert_eq!(exec.phase(), RecorderPhase::Stopping);

        let effects = exec.on_batch_settled(gen, Ok("Final clip".into()));
        let appends: Vec<&RecorderEffect> = effects
            .iter()
            .filter(|e| matches!(e, RecorderEffect::AppendText { .. }))
            .collect();
        assert_eq!(appends.len(), 1);
        assert_eq!(
            appends[0],
            &RecorderEffect::AppendText {
                dest: "main".into(),
                text: "Final clip".into(),
            }
        );
        assert_eq!(exec.phase(), RecorderPhase::Idle);
        // Re-settle of the same text never appends twice.
        let again = exec.on_batch_settled(gen, Ok("Final clip".into()));
        assert!(again.is_empty(), "{again:?}");
    }

    // parity: learnharness/components/dictation.tsx:86-88 (joinDictation) — spec 06 §2.10
    #[test]
    fn insert_is_end_append_join_semantics() {
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
            )
            .expect("start");
        let _job = exec.stop().expect("job");
        let effects = exec.on_batch_settled(gen, Ok("hello world".into()));
        let text = effects
            .iter()
            .find_map(|e| match e {
                RecorderEffect::AppendText { text, .. } => Some(text.clone()),
                _ => None,
            })
            .expect("append effect");
        // The composer insert is read-modify-write at settle time.
        assert_eq!(join_dictation("draft  ", &text), "draft hello world");
        assert_eq!(join_dictation("", &text), "hello world");
        assert_eq!(join_dictation("draft", &text), "draft hello world");
    }

    #[test]
    fn empty_recording_settles_without_a_job() {
        let mut exec = DictationExecutor::new();
        exec.start(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, Vec::new())),
        )
        .expect("start");
        assert!(exec.stop().is_none());
        assert_eq!(exec.phase(), RecorderPhase::Idle);
        assert_eq!(exec.error(), None);
    }

    // parity: learnharness/components/dictation-engines.ts:164-170 — spec 06 §2.10
    #[test]
    fn batch_sink_truncates_at_cap_and_reports_limit() {
        let mut sink = BatchSink::new();
        sink.push_frame(&vec![7u8; 100], 0.0);
        // Prefill to just under the cap, then overshoot in one frame.
        sink.pcm = vec![0u8; DICTATION_MAX_PCM_BYTES - 100];
        sink.push_frame(&vec![7u8; 4096], 0.1);
        assert_eq!(sink.pcm.len(), DICTATION_MAX_PCM_BYTES);
        assert!(sink.limit_hit());
        assert_eq!(sink.last_rms(), 0.1);
    }

    #[test]
    fn snapshot_config_value_matches_batch_shape() {
        let snap = groq_snapshot();
        let value = snap.config_value().expect("config");
        assert_eq!(value["engine"], "groq");
        assert_eq!(value["language"], "en");
        assert_eq!(value["customBaseUrl"], "");
        assert_eq!(value["customModel"], "");
        assert_eq!(value["groqModel"], "whisper-large-v3-turbo");
        // The backend's own parser accepts what we build.
        assert!(lh_server::stt::parse_batch_config_snapshot(&value).is_some());
    }

    #[test]
    fn stop_start_cycle_repeats_cleanly() {
        let mut exec = DictationExecutor::new();
        for _ in 0..2 {
            let gen = exec
                .start(
                    groq_snapshot(),
                    Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                )
                .expect("start");
            assert!(exec.stop().is_some());
            let effects = exec.on_batch_settled(gen, Ok("ok".into()));
            assert!(effects
                .iter()
                .any(|e| matches!(e, RecorderEffect::AppendText { .. })));
            assert_eq!(exec.phase(), RecorderPhase::Idle);
        }
    }
}

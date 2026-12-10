//! GPUI dictation capture core + batch/streaming insert (STT3a + STT3b).
//!
//! Spec: `spec/spikes/stt3-assessment.md` (§1 backend contract, §3 cpal,
//! §4 batch path, §5 scope). The pure recorder law is
//! [`lh_core::dictation::RecorderMachine`] — this module is only an executor
//! for its effects plus the audio pipeline (downmix → linear resample →
//! 2048-sample s16le frames) the oracle worklet implements
//! (`learnharness/public/worklets/pcm-capture.js:15,28,56-60`).
//!
//! Batch engines (STT3a): capture → `App::transcribe_batch` → end-append
//! insert. Deepgram (STT3b): capture → [`StreamingSink`] → a forwarder task
//! on the lh-server Tokio runtime owning the backend
//! `DeepgramSessionHandle` → finals settle → end-append insert. Nothing
//! textual renders during recording (oracle law, finals-only settle).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::*;
use lh_core::dictation::{
    join_dictation, rms_to_meter, ActiveElsewhere, DictationEngine, DictationTransportError,
    PcmAccumulator, RecorderEffect, RecorderMachine, RecorderPhase, DICTATION_ACTIVE_ELSEWHERE,
    DICTATION_MAX_PCM_BYTES, DICTATION_SAMPLE_RATE,
};
use lh_server::stt::DeepgramSessionHandle;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::app_view::LearnHarnessApp;
use crate::runtime::BackendBridge;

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
/// Fallback refusal used only when a Deepgram run is started without a
/// streaming opener (the batch-only `start` entry): Deepgram has no batch
/// path (the backend 404s it, `lh-server` stt.rs), so honest
/// unavailability is surfaced instead of faking a batch transcription.
/// The production toggle always supplies the bridge opener (STT3b), so
/// keyed Deepgram records stream instead of refusing.
pub const ERR_DEEPGRAM_NOT_YET: &str =
    "Deepgram dictation is not available in the desktop app yet.";
/// Parakeet model not ready (missing or downloading). TS:
/// `DictationSetupError("Download the Parakeet speech model", "dictation")`
/// (`components/dictation-engines.ts:209`); refuses before the mic, no
/// fallback engine (`components/dictation-engines.ts:198,206-209`).
pub const ERR_PARAKEET_MODEL_NOT_DOWNLOADED: &str = "Download the Parakeet speech model";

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

// ─── streaming sink + backend forwarder (STT3b) ─────────────────────────────

/// One command from the capture/executor side to the Deepgram forwarder
/// task that owns the backend session handle. A single ordered channel
/// guarantees the mic-live `Start` is processed after every frame queued
/// before it, and `Finish` after the flushed tail frame — capture stops
/// (tail pushed) before the executor sends `Finish`.
#[derive(Debug)]
pub enum StreamCmd {
    Push(Vec<u8>),
    /// Mic-live signal: open the socket now (TS `session.connect()`,
    /// `dictation.tsx:291`; backend `start()`).
    Start,
    /// Stop and settle with the assembled finals (TS `session.finish()`).
    Finish,
    /// Discard the run (TS `session.cancel()` resolving `""`).
    Cancel,
}

/// A dictation settle failure as the bridge reports it: the exact message
/// plus any finalized transcript a transport failure still carries (TS
/// `DictationTransportError` appends its words before rejecting finish,
/// `dictation.tsx:270`). Batch failures carry an empty transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationSettleFailure {
    pub message: String,
    pub transcript: String,
}

impl DictationSettleFailure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            transcript: String::new(),
        }
    }

    pub fn from_transport(error: DictationTransportError) -> Self {
        Self {
            message: error.message,
            transcript: error.transcript,
        }
    }
}

/// [`FrameSink`] for the Deepgram streaming engine (assessment §5-STT3b):
/// every 2048-sample s16le frame goes straight to the forwarder channel
/// (the backend driver's own 256-frame drop-oldest pre-open queue absorbs
/// the socket-not-yet-open window — not reimplemented here). `push_frame`
/// never blocks: a tokio unbounded send from the capture callback thread.
pub struct StreamingSink {
    tx: mpsc::UnboundedSender<StreamCmd>,
    last_rms: f32,
    frames: usize,
}

impl StreamingSink {
    pub fn new(tx: mpsc::UnboundedSender<StreamCmd>) -> Self {
        Self {
            tx,
            last_rms: 0.0,
            frames: 0,
        }
    }

    /// The mic-live signal (socket opens in the backend driver only now).
    pub fn start(&self) {
        let _ = self.tx.send(StreamCmd::Start);
    }

    pub fn request_finish(&self) {
        let _ = self.tx.send(StreamCmd::Finish);
    }

    pub fn request_cancel(&self) {
        let _ = self.tx.send(StreamCmd::Cancel);
    }

    /// Latest frame RMS; read by the STT3c meter tick.
    #[allow(dead_code)]
    pub fn last_rms(&self) -> f32 {
        self.last_rms
    }

    /// Frames pushed this run (test/meter observability seam).
    #[allow(dead_code)]
    pub fn frames(&self) -> usize {
        self.frames
    }
}

impl FrameSink for StreamingSink {
    fn push_frame(&mut self, pcm16le_16k: &[u8], rms: f32) {
        self.last_rms = rms;
        self.frames += 1;
        // A gone receiver means the run already finished/cancelled; the
        // backend ignores post-settle frames the same way.
        let _ = self.tx.send(StreamCmd::Push(pcm16le_16k.to_vec()));
    }
}

/// The recorder-facing surface of one live Deepgram session, as the
/// forwarder drives it. Production is
/// [`lh_server::stt::DeepgramSessionHandle`]; the boxed `finish` keeps
/// this crate free of an async-trait dependency (the trait has exactly
/// one production impl).
pub trait StreamHandle: Send {
    fn push_pcm(&mut self, frame: Vec<u8>);
    fn start(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
    fn finish(
        &mut self,
    ) -> Pin<Box<dyn Future<Output = Result<String, DictationTransportError>> + Send + '_>>;
    fn cancel(&mut self);
}

impl StreamHandle for DeepgramSessionHandle {
    fn push_pcm(&mut self, frame: Vec<u8>) {
        DeepgramSessionHandle::push_pcm(self, frame);
    }

    fn start(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        // Fully-qualified inherent call: unqualified `self.start()` here
        // would resolve to this trait method and recurse forever.
        Box::pin(async move { DeepgramSessionHandle::start(self).await })
    }

    fn finish(
        &mut self,
    ) -> Pin<Box<dyn Future<Output = Result<String, DictationTransportError>> + Send + '_>> {
        Box::pin(async move { DeepgramSessionHandle::finish(self).await })
    }

    fn cancel(&mut self) {
        DeepgramSessionHandle::cancel(self);
    }
}

/// Drive one streaming session from its command channel until it settles,
/// cancels, or the channel closes (sink dropped). Runs on the lh-server
/// Tokio runtime: the caller spawns it via the bridge's `handle.spawn`
/// (the same mechanism every async `App` bridge method uses), which is
/// also what makes the backend handle's internal `tokio::spawn` legal —
/// the GPUI thread has no runtime context. On `Finish` the settle is
/// reported exactly once; on `Cancel`/close the backend discards and no
/// settle is reported (the executor already bumped its generation).
pub async fn run_deepgram_forwarder<H, F>(
    mut rx: mpsc::UnboundedReceiver<StreamCmd>,
    mut handle: H,
    on_settle: F,
) where
    H: StreamHandle,
    F: FnOnce(Result<String, DictationSettleFailure>),
{
    loop {
        match rx.recv().await {
            Some(StreamCmd::Push(frame)) => handle.push_pcm(frame),
            Some(StreamCmd::Start) => handle.start().await,
            Some(StreamCmd::Finish) => {
                let result = handle
                    .finish()
                    .await
                    .map_err(DictationSettleFailure::from_transport);
                on_settle(result);
                return;
            }
            Some(StreamCmd::Cancel) | None => {
                handle.cancel();
                return;
            }
        }
    }
}

/// Opens one backend Deepgram session for the executor and takes the
/// command receiver. Production is [`BridgeStreamingOpener`]; tests
/// record the channel instead. `open_stream` must be callable from the
/// GPUI thread without entering a Tokio runtime.
pub trait StreamingOpener: Send {
    fn open_stream(&mut self, generation: u64, rx: mpsc::UnboundedReceiver<StreamCmd>);
}

/// Production opener: spawns the session + forwarder on the bridge's
/// Tokio handle (`BackendBridge::start_deepgram_stream`), so
/// `DeepgramSessionHandle::spawn` runs inside the lh-server runtime.
pub struct BridgeStreamingOpener {
    bridge: BackendBridge,
}

impl BridgeStreamingOpener {
    pub fn new(bridge: BackendBridge) -> Self {
        Self { bridge }
    }
}

impl StreamingOpener for BridgeStreamingOpener {
    fn open_stream(&mut self, generation: u64, rx: mpsc::UnboundedReceiver<StreamCmd>) {
        self.bridge.start_deepgram_stream(generation, rx);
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
    /// STT4d gate: Parakeet model downloaded (status `ready`). `false`
    /// covers both `missing` and `downloading` — the oracle refuses any
    /// state other than `"ready"` (`components/dictation-engines.ts:209`).
    pub parakeet_model_ready: bool,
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

// ─── STT4d gate ─────────────────────────────────────────────────────────────

/// Parakeet readiness derived from the backend model status: only
/// `ready` passes; `missing` and `downloading` both refuse (oracle
/// `status.model?.state !== "ready"`, `components/dictation-engines.ts:209`).
/// parity: learnharness/components/dictation-engines.ts:206-209 — spec 06 §2.10
pub(crate) fn parakeet_model_ready(status: &lh_server::local_stt::LocalSttStatus) -> bool {
    matches!(
        status.state,
        lh_server::local_stt::LocalSttModelState::Ready
    )
}

/// Refuse missing setup before opening the mic, mirroring
/// `startDictationSession` (`components/dictation-engines.ts:198-218`):
/// no engine, keyless Deepgram, unconfigured custom, missing cloud key —
/// and Parakeet whose model is not `ready` (STT4d: status-aware, oracle
/// client string, setup deep-link like the keyless refusal). Keyed
/// Deepgram passes the gate (STT3b streams it); the batch-only entry
/// refuses it separately for lack of an opener.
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
                None
            } else {
                setup(ERR_KEYLESS_DEEPGRAM)
            }
        }
        Some(DictationEngine::Parakeet) => {
            if snapshot.parakeet_model_ready {
                None
            } else {
                setup(ERR_PARAKEET_MODEL_NOT_DOWNLOADED)
            }
        }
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

/// Where a settled transcript lands, captured at dictation start (oracle:
/// the destination captured at start receives the append, never a later
/// claim — `components/dictation.tsx:249-250`). DICTREAD adds the
/// reading-thinking destination; DICTDOCK adds the post-reveal dock
/// destinations the oracle registers through the same single
/// `questionTarget` slot (`dictation.tsx:72,101-107`): while the dock
/// claims (`dictationClaim={!revealPending}`, chat.tsx:3004) dictated
/// finals land in the dock's answer field in text mode or its thinking
/// field in select modes (question-dock.tsx:487-513). The composer's
/// machine id stays `"main"` so the existing composer law (including
/// `finishFor("main")` tests) is untouched.
/// parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictationDestination {
    /// The bottom composer (machine id `"main"`).
    Composer,
    /// The reading-thinking field of a reveal-pending teach check.
    QuestionReading,
    /// DICTDOCK: the dock's "Your thinking" field (select modes:
    /// quiz/probe, ask with options — question-dock.tsx:502-506).
    QuestionThinking,
    /// DICTDOCK: the dock's "Your answer" field (text mode:
    /// explain/recall, ask without options — question-dock.tsx:498-501).
    QuestionAnswer,
}

impl DictationDestination {
    /// The [`RecorderMachine`] destination id captured at start.
    pub fn id(&self) -> &'static str {
        match self {
            DictationDestination::Composer => "main",
            DictationDestination::QuestionReading => "question-reading",
            DictationDestination::QuestionThinking => "question-thinking",
            DictationDestination::QuestionAnswer => "question-answer",
        }
    }

    /// Map a machine destination id back to the typed destination.
    /// Unknown/absent ids keep the composer default (today's only other
    /// destination).
    fn from_machine_id(id: Option<&str>) -> Self {
        match id {
            Some("question-reading") => DictationDestination::QuestionReading,
            Some("question-thinking") => DictationDestination::QuestionThinking,
            Some("question-answer") => DictationDestination::QuestionAnswer,
            _ => DictationDestination::Composer,
        }
    }
}

/// Destination selection at toggle time (DICTREAD): while a teach check
/// waits unrevealed, the reading-thinking field owns dictated speech
/// (`claim={revealPending}`, chat.tsx:2967). Kept as the two-way
/// reveal half of the law; the toggle site resolves the full matrix
/// through [`destination_for_question_state`] (DICTDOCK).
/// parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
pub fn destination_for_reveal_pending(reveal_pending: bool) -> DictationDestination {
    if reveal_pending {
        DictationDestination::QuestionReading
    } else {
        DictationDestination::Composer
    }
}

/// Destination selection for a live question draft at toggle time
/// (DICTDOCK): the oracle's two claims over the one `questionTarget`
/// slot resolve in claim order — the reading field claims while
/// reveal-pending (`claim={revealPending}`, chat.tsx:2967); once
/// revealed (or for a never-reveal question: probe/prediction, the
/// `dictationClaim` default true, question-dock.tsx:209-213) the dock
/// reclaims (`dictationClaim={!revealPending}`, chat.tsx:3004) and
/// its append is mode-keyed, never focus-keyed: text mode → the
/// answer field, select modes → the thinking field
/// (question-dock.tsx:487-513, mode at :420-429). No draft → the
/// composer (the toggle site's `None` arm).
/// parity: learnharness/components/question-dock.tsx:487-513 — spec 06 §2.10
pub fn destination_for_question_state(
    reveal_pending: bool,
    text_mode: bool,
) -> DictationDestination {
    if reveal_pending {
        DictationDestination::QuestionReading
    } else if text_mode {
        DictationDestination::QuestionAnswer
    } else {
        DictationDestination::QuestionThinking
    }
}

/// Executor for [`RecorderMachine`] effects over the batch (non-Deepgram)
/// and streaming (Deepgram, STT3b) paths. The destination is captured at
/// start (composer, machine id `"main"`; the reading-thinking field,
/// DICTREAD; the post-reveal dock thinking/answer fields, DICTDOCK).
/// The machine owns transition law; this struct owns the
/// capture, the active sink (batch PCM or streaming channel), and the
/// recording-time snapshot.
pub struct DictationExecutor {
    machine: RecorderMachine,
    capture: Option<Box<dyn AudioCapture>>,
    sink: Option<Arc<Mutex<BatchSink>>>,
    stream_sink: Option<Arc<Mutex<StreamingSink>>>,
    snapshot: Option<RecordingSnapshot>,
    setup_error: bool,
    /// A batch job / streaming finish is in flight (phase `Stopping`
    /// awaiting settle).
    in_flight: bool,
    /// Generation of a submit (composer send) waiting for this run to
    /// settle — the finish-before-submit gate (oracle `finishFor`,
    /// `dictation.tsx:315`). Cleared when the submit is taken, when the
    /// settle fails (draft retained, explicit resend — continuations
    /// law), and on cancel/navigation.
    pending_submit_gen: Option<u64>,
    /// DICTDOCK: the gated submit is the QUESTION submit (dock
    /// destination) rather than the composer submit — set and cleared
    /// in lockstep with `pending_submit_gen`, read by the settle
    /// handler before [`Self::take_pending_submit`] consumes the gate
    /// so it re-enters the right submit.
    pending_submit_is_question: bool,
    /// A reveal (reading-field Enter / collapsed-bar open, DICTREAD) is
    /// waiting for this run — which targets the reading field — to
    /// settle, so the spoken flush lands in the field before the check
    /// opens (oracle `finishDictation().then(expandAndReveal)`,
    /// chat.tsx:2961). Cleared on failed settle (oracle's reject arm
    /// does not reveal), on cancel, and when the reveal is taken.
    pending_reveal: bool,
    /// STT3c meter ring (48 cells, 60 ms ticks, reset on activate).
    meter: MeterRing,
    /// The 60 ms meter tick task while a run is active (STT3c).
    meter_task: Option<Task<()>>,
    meter_running: bool,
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

fn stream_sink_last_rms(sink: &Option<Arc<Mutex<StreamingSink>>>) -> f32 {
    match sink {
        Some(s) => match s.lock() {
            Ok(g) => g.last_rms(),
            Err(e) => e.into_inner().last_rms(),
        },
        None => 0.0,
    }
}

fn with_stream_sink<R>(
    sink: &Option<Arc<Mutex<StreamingSink>>>,
    f: impl FnOnce(&mut StreamingSink) -> R,
) -> Option<R> {
    match sink {
        Some(s) => match s.lock() {
            Ok(mut g) => Some(f(&mut g)),
            Err(e) => Some(f(&mut e.into_inner())),
        },
        None => None,
    }
}

impl DictationExecutor {
    pub fn new() -> Self {
        Self {
            machine: RecorderMachine::new(),
            capture: None,
            sink: None,
            stream_sink: None,
            snapshot: None,
            setup_error: false,
            in_flight: false,
            pending_submit_gen: None,
            pending_submit_is_question: false,
            pending_reveal: false,
            meter: MeterRing::new(),
            meter_task: None,
            meter_running: false,
        }
    }

    pub fn phase(&self) -> RecorderPhase {
        self.machine.phase
    }

    /// The destination captured at the current/last start (DICTREAD).
    /// Before any start this is the composer default.
    pub fn destination(&self) -> DictationDestination {
        DictationDestination::from_machine_id(self.machine.destination.as_deref())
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
        if self.stream_sink.is_some() {
            stream_sink_last_rms(&self.stream_sink)
        } else {
            sink_last_rms(&self.sink)
        }
    }

    /// Whether the live run streams (Deepgram) rather than batches.
    #[allow(dead_code)]
    pub fn is_streaming(&self) -> bool {
        self.stream_sink.is_some()
    }

    /// Batch entry: idle → capture live for a non-Deepgram engine.
    /// Pre-mic refusals and capture-open failures settle back to idle
    /// with `error` set; the capture is never opened on refusal
    /// (`tests/dictation-flow.test.tsx:258`). Keyed Deepgram refuses
    /// here for lack of a streaming opener ([`ERR_DEEPGRAM_NOT_YET`]);
    /// the production toggle uses [`Self::start_streaming`] for it.
    #[allow(dead_code)] // composer-default entry; production toggle uses start_with_destination
    pub fn start(
        &mut self,
        snapshot: RecordingSnapshot,
        capture: Box<dyn AudioCapture>,
    ) -> Result<u64, DictationRefusal> {
        self.start_inner(snapshot, capture, None, DictationDestination::Composer)
    }

    /// Batch entry with an explicit destination captured at start
    /// (DICTREAD: the reading-thinking field while a teach check waits
    /// unrevealed). parity: learnharness/components/chat.tsx:2951-2972 —
    /// spec 06 §2.10
    pub fn start_with_destination(
        &mut self,
        snapshot: RecordingSnapshot,
        capture: Box<dyn AudioCapture>,
        destination: DictationDestination,
    ) -> Result<u64, DictationRefusal> {
        self.start_inner(snapshot, capture, None, destination)
    }

    /// Streaming entry (Deepgram engine, STT3b): open the backend
    /// session via `opener` (spawned inside the lh-server Tokio runtime
    /// by the production bridge opener), start capture into a
    /// [`StreamingSink`], then send the mic-live `Start` — the backend
    /// socket opens only then, queuing any frames already pushed
    /// (oracle order: session → mic/graph live → `session.connect()`,
    /// `dictation.tsx:261-291`). No `on_ready` is folded in: the server
    /// session exposes no ready callback to this layer (STT3b scope =
    /// mint hunks only), so the machine stays `Connecting` — which the
    /// toggle, stop, and finish paths treat exactly like `Recording`,
    /// and the oracle `DictationBar` likewise has no connecting label
    /// (active = Stop pill, `dictation.tsx:365-369`).
    #[allow(dead_code)] // composer-default entry; production toggle uses start_streaming_with_destination
    pub fn start_streaming(
        &mut self,
        snapshot: RecordingSnapshot,
        capture: Box<dyn AudioCapture>,
        opener: &mut dyn StreamingOpener,
    ) -> Result<u64, DictationRefusal> {
        self.start_inner(
            snapshot,
            capture,
            Some(opener),
            DictationDestination::Composer,
        )
    }

    /// Streaming entry with an explicit destination captured at start
    /// (DICTREAD). parity: learnharness/components/chat.tsx:2951-2972 —
    /// spec 06 §2.10
    pub fn start_streaming_with_destination(
        &mut self,
        snapshot: RecordingSnapshot,
        capture: Box<dyn AudioCapture>,
        opener: &mut dyn StreamingOpener,
        destination: DictationDestination,
    ) -> Result<u64, DictationRefusal> {
        self.start_inner(snapshot, capture, Some(opener), destination)
    }

    fn start_inner(
        &mut self,
        snapshot: RecordingSnapshot,
        mut capture: Box<dyn AudioCapture>,
        opener: Option<&mut dyn StreamingOpener>,
        destination: DictationDestination,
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
        let (gen, _effects) = match self.machine.start(destination.id(), engine) {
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
        if engine == DictationEngine::Deepgram {
            let Some(opener) = opener else {
                // Batch-only entry: no streaming opener, no batch path.
                self.machine.on_session_error(gen, "", ERR_DEEPGRAM_NOT_YET);
                self.setup_error = true;
                return Err(DictationRefusal {
                    message: ERR_DEEPGRAM_NOT_YET.to_string(),
                    setup: true,
                });
            };
            // Spawn the backend session first (warm mint kicks off
            // concurrently inside the runtime); frames pushed before the
            // mic-live Start queue backend-side, drop-oldest at 256.
            let (tx, rx) = mpsc::unbounded_channel();
            opener.open_stream(gen, rx);
            let sink = Arc::new(Mutex::new(StreamingSink::new(tx)));
            return match capture.start(Box::new(Arc::clone(&sink))) {
                Ok(()) => {
                    self.capture = Some(capture);
                    self.stream_sink = Some(Arc::clone(&sink));
                    self.snapshot = Some(snapshot);
                    self.setup_error = false;
                    self.in_flight = false;
                    self.meter.reset();
                    // Mic graph is live: signal the socket to open.
                    with_stream_sink(&self.stream_sink, |s| s.start());
                    Ok(gen)
                }
                Err(_) => {
                    with_stream_sink(&Some(sink), |s| s.request_cancel());
                    self.machine.on_session_error(gen, "", ERR_MIC_DENIED);
                    Err(DictationRefusal {
                        message: ERR_MIC_DENIED.to_string(),
                        setup: false,
                    })
                }
            };
        }
        let sink = Arc::new(Mutex::new(BatchSink::new()));
        match capture.start(Box::new(Arc::clone(&sink))) {
            Ok(()) => {
                self.capture = Some(capture);
                self.sink = Some(sink);
                self.snapshot = Some(snapshot);
                self.setup_error = false;
                self.in_flight = false;
                self.meter.reset();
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

    /// Stop capture. Batch: produce the batch job (empty settles
    /// `Ok("")` with no upload, exactly like the oracle batch session,
    /// `dictation-engines.ts:181`). Streaming: flush the tail frame into
    /// the sink channel, then queue `Finish` after it (same channel =
    /// ordering) and return no job — the forwarder settles
    /// asynchronously and the result arrives as a settle event.
    /// Idempotent: a second stop while in flight is a no-op (oracle
    /// toggle during `stopping` does nothing, `dictation.tsx:322-325`).
    pub fn stop(&mut self) -> Option<BatchJob> {
        if self.in_flight || self.machine.phase == RecorderPhase::Idle {
            return None;
        }
        let gen = self.machine.generation;
        self.machine.stop(gen);
        if self.stream_sink.is_some() {
            if let Some(mut capture) = self.capture.take() {
                capture.stop();
            }
            with_stream_sink(&self.stream_sink, |s| s.request_finish());
            self.stream_sink = None;
            self.snapshot = None;
            self.in_flight = true;
            return None;
        }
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
    /// generation bumps so a late settle appends nothing, and a pending
    /// finish-before-submit is dropped (navigation/cancel discards —
    /// STT3a law). Streaming additionally queues `Cancel` after the
    /// capture tail: the backend settles `Ok("")` discarding all finals.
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
        if self.stream_sink.is_some() {
            with_stream_sink(&self.stream_sink, |s| s.request_cancel());
        }
        self.stream_sink = None;
        self.sink = None;
        self.snapshot = None;
        self.in_flight = false;
        self.setup_error = false;
        self.pending_submit_gen = None;
        self.pending_submit_is_question = false;
        self.pending_reveal = false;
    }

    /// Finish-before-submit gate (oracle `finishFor("main")`,
    /// `dictation.tsx:315-316`): a composer submit while this run is
    /// active must wait for its settle — the transcript lands in the
    /// field first, then the submit proceeds reading the updated value.
    /// Idle → `Proceed`. A run targeting another destination (DICTREAD:
    /// the reading field) is a wrong-destination finish for the composer
    /// and resolves at once without stopping it (oracle `finishFor`
    /// wrong-destination law, `dictation.tsx:315`). Active composer run
    /// → stop now (dispatching the batch job when one is produced) and
    /// `Wait`; the caller must not submit until
    /// [`Self::take_pending_submit`] fires after settle. An empty batch
    /// recording settles synchronously inside `stop`, so it resolves
    /// `Proceed` immediately.
    /// parity: learnharness/tests/dictation-continuations.test.tsx:98-119 — spec 06 §2.10
    pub fn begin_finish_for_submit(&mut self) -> SubmitGate {
        self.begin_finish_for_submit_inner(DictationDestination::Composer, false)
    }

    /// DICTDOCK — finish-before-submit for the QUESTION submit (oracle
    /// dock `submit()`, question-dock.tsx:547-559: finish dictation
    /// first, let the finals land in the dock field, then build the
    /// answer from the flushed values). Destination-keyed exactly as
    /// the composer gate: only a run targeting `destination` (the
    /// draft's dock thinking/answer destination) waits; a
    /// composer/reading run is a wrong-destination finish and the
    /// submit proceeds at once without stopping it (`finishFor`,
    /// dictation.tsx:315). Symmetrically the composer gate proceeds
    /// at once on a dock run. The settle handler re-enters the
    /// question submit via [`Self::pending_submit_is_question`].
    /// parity: learnharness/components/question-dock.tsx:547-559 — spec 06 §2.10
    pub fn begin_finish_for_question_submit(
        &mut self,
        destination: DictationDestination,
    ) -> SubmitGate {
        self.begin_finish_for_submit_inner(destination, true)
    }

    fn begin_finish_for_submit_inner(
        &mut self,
        destination: DictationDestination,
        is_question: bool,
    ) -> SubmitGate {
        if self.machine.phase != RecorderPhase::Idle && self.destination() != destination {
            self.pending_submit_gen = None;
            self.pending_submit_is_question = false;
            return SubmitGate::Proceed;
        }
        match self.machine.phase {
            RecorderPhase::Idle => {
                self.pending_submit_gen = None;
                self.pending_submit_is_question = false;
                SubmitGate::Proceed
            }
            RecorderPhase::Stopping => {
                self.pending_submit_gen = Some(self.machine.generation);
                self.pending_submit_is_question = is_question;
                SubmitGate::Wait(None)
            }
            RecorderPhase::Connecting | RecorderPhase::Recording => {
                self.pending_submit_gen = Some(self.machine.generation);
                self.pending_submit_is_question = is_question;
                let job = self.stop();
                if self.machine.phase == RecorderPhase::Idle {
                    self.pending_submit_gen = None;
                    self.pending_submit_is_question = false;
                    SubmitGate::Proceed
                } else {
                    SubmitGate::Wait(job)
                }
            }
        }
    }

    /// Whether the currently gated submit is the question submit
    /// (DICTDOCK). Read BEFORE [`Self::take_pending_submit`] consumes
    /// the gate; false when nothing is gated.
    pub fn pending_submit_is_question(&self) -> bool {
        self.pending_submit_gen.is_some() && self.pending_submit_is_question
    }

    /// After a settle has been folded in (and any transcript appended):
    /// has a gated submit cleared to run? Fires once, only on a
    /// successful settle back to idle. A failed settle clears the gate
    /// (draft retained; the user resends explicitly — oracle
    /// continuations law, `dictation-continuations.test.tsx:116`).
    pub fn take_pending_submit(&mut self) -> bool {
        if self.machine.phase != RecorderPhase::Idle || self.machine.error.is_some() {
            return false;
        }
        let taken = self.pending_submit_gen.take().is_some();
        if taken {
            self.pending_submit_is_question = false;
        }
        taken
    }

    /// Finish-before-reveal gate (DICTREAD; oracle reading-field `onOpen`,
    /// chat.tsx:2961: `finishDictation().then(expandAndReveal)`): opening
    /// a reveal-pending teach check while a run targeting the reading
    /// field is active must wait for its settle — the spoken flush lands
    /// in the reading field first, then the reveal proceeds. Idle → the
    /// caller reveals immediately (`RevealGate::Proceed`, today's
    /// behavior). A run targeting another destination resolves at once
    /// without stopping it (wrong-destination finish law). Active
    /// reading run → stop now (dispatching the batch job when one is
    /// produced) and `Wait`; the caller must not reveal until
    /// [`Self::take_pending_reveal`] fires after settle. An empty batch
    /// recording settles synchronously inside `stop`, so it resolves
    /// `Proceed` immediately.
    /// parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
    pub fn begin_finish_for_reveal(&mut self) -> RevealGate {
        match self.machine.phase {
            RecorderPhase::Idle => {
                self.pending_reveal = false;
                RevealGate::Proceed
            }
            RecorderPhase::Connecting | RecorderPhase::Recording | RecorderPhase::Stopping => {
                if self.destination() != DictationDestination::QuestionReading {
                    self.pending_reveal = false;
                    return RevealGate::Proceed;
                }
                match self.machine.phase {
                    RecorderPhase::Stopping => {
                        self.pending_reveal = true;
                        RevealGate::Wait(None)
                    }
                    _ => {
                        self.pending_reveal = true;
                        let job = self.stop();
                        if self.machine.phase == RecorderPhase::Idle {
                            self.pending_reveal = false;
                            RevealGate::Proceed
                        } else {
                            RevealGate::Wait(job)
                        }
                    }
                }
            }
        }
    }

    /// After a settle has been folded in (and any transcript appended):
    /// has a gated reveal cleared to run? Fires once, only on a
    /// successful settle back to idle. A failed settle clears the gate
    /// (the oracle's finish reject arm does not reveal,
    /// chat.tsx:2961 `() => {}`).
    pub fn take_pending_reveal(&mut self) -> bool {
        if self.machine.phase != RecorderPhase::Idle || self.machine.error.is_some() {
            return false;
        }
        let pending = self.pending_reveal;
        self.pending_reveal = false;
        pending
    }

    /// A settle landed: fold through the machine (stale generations are
    /// ignored completely) and hand the effects to the caller. This is
    /// the one settle shape both engines share; the batch/stream
    /// wrappers below adapt their result types to it.
    /// parity: learnharness/tests/dictation-flow.test.tsx:204 — a failed
    /// transcription is a visible error, never a successful empty text.
    pub fn on_dictation_settled(
        &mut self,
        gen: u64,
        result: Result<String, DictationSettleFailure>,
    ) -> Vec<RecorderEffect> {
        let current = gen == self.machine.generation;
        match result {
            Ok(text) => {
                if current {
                    self.in_flight = false;
                }
                self.machine.on_session_result(gen, &text)
            }
            Err(failure) => {
                if current {
                    self.in_flight = false;
                    self.setup_error = failure.message == ERR_KEYLESS_DEEPGRAM;
                    // Failed speech aborts a gated submit (its waiter
                    // rejects in the oracle); the draft — including any
                    // carried transcript appended by the machine — is
                    // retained for an explicit resend.
                    if self.pending_submit_gen == Some(gen) {
                        self.pending_submit_gen = None;
                        self.pending_submit_is_question = false;
                    }
                    // Likewise a gated reveal (DICTREAD): the oracle's
                    // finish reject arm does not reveal (chat.tsx:2961).
                    self.pending_reveal = false;
                }
                self.machine
                    .on_session_error(gen, &failure.transcript, &failure.message)
            }
        }
    }

    /// Batch settle adapter (STT3a semantics unchanged: a plain error
    /// message, never a transcript). Production goes through
    /// [`Self::on_dictation_settled`]; kept as the executor test seam.
    /// parity: learnharness/tests/dictation-flow.test.tsx:204 — spec 06 §2.10
    #[allow(dead_code)]
    pub fn on_batch_settled(
        &mut self,
        gen: u64,
        result: Result<String, String>,
    ) -> Vec<RecorderEffect> {
        self.on_dictation_settled(gen, result.map_err(DictationSettleFailure::new))
    }

    /// Streaming settle adapter: a transport failure still appends its
    /// finalized transcript and surfaces its message (oracle
    /// `DictationTransportError` arm, `dictation.tsx:270`). Production
    /// goes through [`Self::on_dictation_settled`]; kept as the test seam.
    /// parity: learnharness/tests/dictation-flow.test.tsx:215 — spec 06 §2.10
    #[allow(dead_code)]
    pub fn on_stream_settled(
        &mut self,
        gen: u64,
        result: Result<String, DictationTransportError>,
    ) -> Vec<RecorderEffect> {
        self.on_dictation_settled(gen, result.map_err(DictationSettleFailure::from_transport))
    }
}

/// Outcome of [`DictationExecutor::begin_finish_for_reveal`] (DICTREAD).
#[derive(Debug, PartialEq)]
pub enum RevealGate {
    /// Nothing to wait for: reveal now.
    Proceed,
    /// Reveal is gated on the reading-field run's settle. `Some(job)`
    /// (batch only) must be dispatched by the caller before returning.
    Wait(Option<BatchJob>),
}

/// Outcome of [`DictationExecutor::begin_finish_for_submit`].
#[derive(Debug, PartialEq)]
pub enum SubmitGate {
    /// Nothing to wait for: submit now.
    Proceed,
    /// Submit is gated on the run's settle. `Some(job)` (batch only)
    /// must be dispatched by the caller before returning.
    Wait(Option<BatchJob>),
}

// ─── STT3c meter strip + dictation keys ─────────────────────────────────────

/// Meter refresh cadence while a run is active. TS: `METER_TICK_MS`
/// (`components/dictation.tsx:21`).
/// parity: learnharness/components/dictation.tsx:21 — spec 06 §2.10
pub const METER_TICK_MS: u64 = 60;
/// Meter cell count (fixed; the oracle's width-fit clamp deferred, STT3c
/// brief). TS: `METER_CELLS` (`components/dictation.tsx:22`).
/// parity: learnharness/components/dictation.tsx:22 — spec 06 §2.10
pub const METER_CELLS: usize = 48;

/// Cell bar height for a normalized level: `2 + round(v * 14)` px.
/// TS: `style={{ height: `${2 + Math.round(v * 14)}px` }}`
/// (`components/dictation.tsx:374`).
/// parity: learnharness/components/dictation.tsx:374 — spec 06 §2.10
pub fn meter_cell_height_px(level: f32) -> f32 {
    2.0 + (level * 14.0).round()
}

/// Ring of the last [`METER_CELLS`] meter levels, oldest first. Each tick
/// drops the oldest cell and appends `rms_to_meter(last_rms)` — the oracle
/// interval body (`components/dictation.tsx:343`):
/// `setLevels(ring => [...ring.slice(1), rmsToMeter(levelRef.current)])`.
/// Reset to zeros when a run becomes active (`dictation.tsx:342`).
/// parity: learnharness/components/dictation.tsx:340-345 — spec 06 §2.10
#[derive(Debug, Clone, PartialEq)]
pub struct MeterRing {
    levels: Vec<f32>,
}

impl Default for MeterRing {
    fn default() -> Self {
        Self::new()
    }
}

impl MeterRing {
    pub fn new() -> Self {
        Self {
            levels: vec![0.0; METER_CELLS],
        }
    }

    pub fn reset(&mut self) {
        self.levels.iter_mut().for_each(|v| *v = 0.0);
    }

    /// Push one tick: `rms_to_meter` of the frame RMS the capture last
    /// reported (`lh_core::dictation::rms_to_meter`, −50…−10 dB).
    pub fn tick(&mut self, rms: f32) {
        self.levels.rotate_left(1);
        let last = self.levels.len() - 1;
        self.levels[last] = rms_to_meter(f64::from(rms)) as f32;
    }

    pub fn levels(&self) -> &[f32] {
        &self.levels
    }
}

/// What a root key-down means for dictation (STT3c).
/// parity: learnharness/src/core/keyboard.ts:62 — spec 06 §2.10
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictationKeyAction {
    /// Mod+D toggles (start when idle, stop when recording).
    Toggle,
    /// Esc cancels only while a run is active.
    Cancel,
    /// Not ours: do nothing (and never stop propagation).
    None,
}

/// Pure Mod+D / Esc predicate for the root key handler. Oracle law:
/// `mod+d` is a global binding (`src/core/keyboard.ts:62`, dispatched even
/// while typing — the typing-swallow exempts mod chords,
/// `keyboard-shortcuts.tsx:120`); Esc dispatches
/// `lh:kbd-cancel-dictation` (`keyboard-shortcuts.tsx:105`) which cancels
/// only when a recording owner exists (`components/dictation.tsx:35-37`).
/// parity: learnharness/components/dictation.tsx:29-47 — spec 06 §2.10
pub fn dictation_key_action(
    key: &str,
    control: bool,
    platform: bool,
    dictation_active: bool,
) -> DictationKeyAction {
    if (control || platform) && key.eq_ignore_ascii_case("d") {
        return DictationKeyAction::Toggle;
    }
    if dictation_active && (key.eq_ignore_ascii_case("escape") || key.eq_ignore_ascii_case("esc")) {
        return DictationKeyAction::Cancel;
    }
    DictationKeyAction::None
}

impl DictationExecutor {
    /// Meter levels for the composer strip (oldest first, 48 cells).
    pub fn meter_levels(&self) -> &[f32] {
        self.meter.levels()
    }

    /// One meter tick: push the live sink's last RMS. No-op while idle
    /// (the oracle interval exists only while active, `dictation.tsx:341`).
    pub fn meter_tick(&mut self) {
        if self.phase() == RecorderPhase::Idle {
            return;
        }
        let rms = self.last_rms();
        self.meter.tick(rms);
    }

    pub fn meter_running(&self) -> bool {
        self.meter_running
    }
}

impl LearnHarnessApp {
    /// Ensure the 60 ms meter tick loop is running (STT3c). Spawned lazily
    /// from render while dictation is active (assessment §STT3c: repainted
    /// on a 60 ms `cx.spawn` timer while active); the loop polls
    /// `last_rms` into the ring, notifies, and exits as soon as the phase
    /// returns to idle — no busy-loop, no task while idle.
    pub fn ensure_meter_tick(&mut self, cx: &mut Context<Self>) {
        if self.dictation.meter_running() {
            return;
        }
        self.dictation.meter_running = true;
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(METER_TICK_MS))
                    .await;
                let keep = this.update(cx, |app, cx| {
                    if app.dictation.phase() == RecorderPhase::Idle {
                        // The finished handle stays stored until the next
                        // `ensure` replaces it; `meter_running` is the gate.
                        app.dictation.meter_running = false;
                        return false;
                    }
                    app.dictation.meter_tick();
                    cx.notify();
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        });
        self.dictation.meter_task = Some(task);
    }
}

// ─── GPUI wiring (composer toggle + end-append insert) ──────────────────────

impl LearnHarnessApp {
    /// The stats-bar Dictate slot toggle:
    /// idle → snapshot settings fresh, refuse missing setup before the
    /// mic, start capture (Deepgram streams via the bridge opener,
    /// other engines batch); recording → stop (batch: transcribe;
    /// streaming: finish), insert at settle; stopping → no-op. A
    /// setup-error label clicks through to Settings Providers (the
    /// dictation settings row itself is inert in GPUI — assessment
    /// blocker 6), mirroring the oracle keyless deep-link.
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
                // DICTREAD+DICTDOCK: capture the destination at start —
                // while a teach check waits unrevealed the
                // reading-thinking field owns dictated speech
                // (chat.tsx:2967 claim); once revealed (or a
                // never-reveal question) the dock reclaims per its
                // mode: answer field in text mode, thinking field in
                // select modes (chat.tsx:3004, question-dock.tsx:487-513);
                // no draft → the composer.
                let destination = match self.question_draft.as_ref() {
                    Some(d) => destination_for_question_state(d.reveal_pending(), d.text_mode),
                    None => DictationDestination::Composer,
                };
                let started = if snapshot.engine == Some(DictationEngine::Deepgram) {
                    let mut opener = BridgeStreamingOpener::new(self.bridge.clone());
                    self.dictation.start_streaming_with_destination(
                        snapshot,
                        Box::new(CpalCapture::new()),
                        &mut opener,
                        destination,
                    )
                } else {
                    self.dictation.start_with_destination(
                        snapshot,
                        Box::new(CpalCapture::new()),
                        destination,
                    )
                };
                match started {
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

    pub(crate) fn dispatch_batch_job(&mut self, job: BatchJob) {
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

    /// Finish-then-reveal sequencing for the reading field (DICTREAD;
    /// oracle `onOpen` when collapsed, chat.tsx:2958-2966, and the
    /// collapsed-bar click, question-dock.tsx:274-276): while a run
    /// targeting the reading field is live, finish it first — the
    /// settle appends to the reading field, then
    /// [`Self::handle_dictation_settled`] reveals. Idle (or a
    /// wrong-destination run) reveals immediately, today's behavior.
    /// parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
    pub(crate) fn request_reveal_after_dictation(&mut self, cx: &mut Context<Self>) {
        match self.dictation.begin_finish_for_reveal() {
            RevealGate::Proceed => {
                if let Some(d) = self.question_draft.as_mut() {
                    d.reveal(cx);
                }
            }
            RevealGate::Wait(job) => {
                if let Some(job) = job {
                    self.dispatch_batch_job(job);
                }
            }
        }
        cx.notify();
    }

    /// Settle (batch or streaming) → machine effects → end-append insert
    /// into the destination captured at start (`join_dictation` +
    /// `set_value`; read-modify-write at settle time, never a stale
    /// mirror) — the composer, DICTREAD the reading-thinking field
    /// while a teach check waits unrevealed, or DICTDOCK the dock's
    /// thinking/answer field post-reveal — warm the next Deepgram
    /// token, and finally release a gated reveal (reading field first)
    /// or gated submit (composer or question, destination-keyed) —
    /// the transcript is in its field before the gated action reads
    /// it (finish-before-submit, oracle `finish` waiter law
    /// `dictation.tsx:307-316`).
    /// parity: learnharness/components/chat.tsx:972 — spec 06 §2.10
    pub(crate) fn handle_dictation_settled(
        &mut self,
        generation: u64,
        result: Result<String, DictationSettleFailure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let effects = self.dictation.on_dictation_settled(generation, result);
        for effect in effects {
            match effect {
                RecorderEffect::AppendText { dest, text } => {
                    let destination = DictationDestination::from_machine_id(Some(&dest));
                    match destination {
                        DictationDestination::Composer => {
                            let current = self.composer_input.read(cx).value().to_string();
                            let joined = join_dictation(&current, &text);
                            self.composer_input.update(cx, |input, cx| {
                                input.set_value(joined, window, cx);
                            });
                            self.composer_input.focus_handle(cx).focus(window, cx);
                        }
                        // DICTREAD: the reading-thinking field owns the
                        // flush while the check waits unrevealed
                        // (chat.tsx:2967 claim; oracle append joins into
                        // the field, reading-thinking.tsx:59-62).
                        // DICTDOCK: post-reveal the dock reclaims —
                        // thinking field in select modes, answer field
                        // in text mode (question-dock.tsx:498-506).
                        // Same join read-modify-write at settle time;
                        // no focus steal — the composer branch's focus
                        // law is composer-only. A draft replaced/gone
                        // at settle drops the append (the oracle's
                        // captured append targets its unmounted form).
                        _ => {
                            let input = match destination {
                                DictationDestination::QuestionReading => self
                                    .question_draft
                                    .as_ref()
                                    .map(|d| d.reading_input.clone()),
                                DictationDestination::QuestionThinking => self
                                    .question_draft
                                    .as_ref()
                                    .map(|d| d.thinking_input.clone()),
                                DictationDestination::QuestionAnswer => self
                                    .question_draft
                                    .as_ref()
                                    .map(|d| d.free_text_input.clone()),
                                DictationDestination::Composer => None,
                            };
                            if let Some(input) = input {
                                let current = input.read(cx).value().to_string();
                                let joined = join_dictation(&current, &text);
                                input.update(cx, |input, cx| {
                                    input.set_value(joined, window, cx);
                                });
                            }
                        }
                    }
                }
                // TS: `warmDeepgram()` after a Deepgram-owned cleanup
                // (`dictation.tsx:212`) — refreshes the App-level cache.
                RecorderEffect::WarmToken => self.bridge.warm_deepgram(),
                _ => {}
            }
        }
        if let Some(message) = self.dictation.error().map(str::to_string) {
            self.action_error = Some(message);
        }
        // DICTREAD: a gated reveal fires after its reading-field append
        // above (finish-then-reveal, chat.tsx:2961). Destination-keyed
        // gates make this and the submit gate mutually exclusive.
        if self.dictation.take_pending_reveal() {
            if let Some(d) = self.question_draft.as_mut() {
                d.reveal(cx);
            }
            cx.notify();
            return;
        }
        // DICTDOCK: peek the gated submit's flavour before taking it —
        // a question submit re-enters `submit_active_question` (reads
        // the dock field with the transcript appended), a composer
        // submit re-enters `submit_composer`. Destination-keyed gates
        // keep them mutually exclusive with the reveal gate above.
        let question_submit = self.dictation.pending_submit_is_question();
        if self.dictation.take_pending_submit() {
            if question_submit {
                self.submit_active_question(window, cx);
            } else {
                // The gated submit now reads the field with the transcript
                // appended; submit_composer rechecks its guards and finds
                // the dictation idle (→ Proceed).
                self.submit_composer(window, cx);
            }
            return;
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    // Targeted imports only: `use super::*` would re-export gpui-kit's
    // `test` proc-macro over the builtin #[test] (recursion-limit error).
    use super::{
        destination_for_question_state, destination_for_reveal_pending, dictation_key_action,
        downmix_mono, meter_cell_height_px, parakeet_model_ready, pre_mic_refusal,
        run_deepgram_forwarder, AudioCapture, BatchSink, CaptureError, CapturePipeline,
        DictationDestination, DictationExecutor, DictationKeyAction, FrameSink, LinearResampler,
        MeterRing, RecordingSnapshot, RevealGate, StreamCmd, StreamingOpener, StreamingSink,
        SubmitGate, ERR_CUSTOM_UNCONFIGURED, ERR_DEEPGRAM_NOT_YET, ERR_KEYLESS_DEEPGRAM,
        ERR_MIC_DENIED, ERR_NO_ENGINE, ERR_PARAKEET_MODEL_NOT_DOWNLOADED, METER_CELLS,
    };
    use lh_core::dictation::{
        join_dictation, DictationEngine, DictationTransportError, RecorderEffect, RecorderPhase,
        DICTATION_MAX_PCM_BYTES,
    };
    use lh_server::local_stt::{LocalSttModelState, LocalSttStatus};
    use lh_server::stt::{
        DeepgramConn, DeepgramMint, DeepgramRecv, DeepgramSessionConfig, DeepgramSessionHandle,
        DeepgramSocket,
    };
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::mpsc;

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
            parakeet_model_ready: false,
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
                (parakeet, ERR_PARAKEET_MODEL_NOT_DOWNLOADED),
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
        // STT3b: keyed Deepgram passes the pre-mic gate (it streams);
        // the batch-only start() above still refused it for lack of an
        // opener, keyless Deepgram keeps the oracle keyless line.
        let mut keyed = groq_snapshot();
        keyed.engine = Some(DictationEngine::Deepgram);
        keyed.deepgram_key_present = true;
        assert!(pre_mic_refusal(&keyed).is_none());
    }

    // ─── STT4d gate ─────────────────────────────────────────────────────────

    fn parakeet_snapshot(parakeet_model_ready: bool) -> RecordingSnapshot {
        RecordingSnapshot {
            engine: Some(DictationEngine::Parakeet),
            language: "en".into(),
            custom_base_url: String::new(),
            custom_model: String::new(),
            groq_model: String::new(),
            deepgram_key_present: false,
            parakeet_model_ready,
            keys_present: vec![],
        }
    }

    fn parakeet_status(state: LocalSttModelState) -> LocalSttStatus {
        LocalSttStatus {
            state,
            total_bytes: 670_576_784,
            id: "parakeet-tdt-0.6b-v3-int8".into(),
            label: "Parakeet v3".into(),
        }
    }

    // parity: learnharness/components/dictation-engines.ts:206-209 — spec 06 §2.10
    #[test]
    fn parakeet_missing_and_downloading_refuse_before_mic() {
        // Both non-ready states derive `false` and refuse through the
        // production toggle entry (`DictationExecutor::start`, the batch
        // arm of `toggle_dictation`): oracle client string, setup class
        // (Settings deep-link), capture never opens, no fallback engine.
        for state in [
            LocalSttModelState::Missing { error: None },
            LocalSttModelState::Downloading {
                received_bytes: 123,
            },
        ] {
            let ready = parakeet_model_ready(&parakeet_status(state));
            assert!(!ready, "only ready passes the gate");
            let starts = Arc::new(AtomicUsize::new(0));
            let mut exec = DictationExecutor::new();
            let capture =
                ScriptedCapture::with_probe(1, 16000, vec![vec![0.0; 16]], Arc::clone(&starts));
            let refusal = exec
                .start(parakeet_snapshot(ready), Box::new(capture))
                .expect_err("must refuse before the mic");
            assert_eq!(refusal.message, ERR_PARAKEET_MODEL_NOT_DOWNLOADED);
            assert!(refusal.setup, "setup/deep-link class: {refusal:?}");
            assert!(exec.error_is_setup());
            assert_eq!(exec.error(), Some(ERR_PARAKEET_MODEL_NOT_DOWNLOADED));
            assert_eq!(exec.phase(), RecorderPhase::Idle);
            assert_eq!(
                starts.load(Ordering::SeqCst),
                0,
                "capture must never open on refusal"
            );
        }
    }

    // parity: learnharness/components/dictation-engines.ts:206-209 — spec 06 §2.10
    #[test]
    fn parakeet_ready_proceeds_through_batch_path() {
        assert!(parakeet_model_ready(&parakeet_status(
            LocalSttModelState::Ready
        )));
        assert!(pre_mic_refusal(&parakeet_snapshot(true)).is_none());
        let starts = Arc::new(AtomicUsize::new(0));
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start(
                parakeet_snapshot(true),
                Box::new(ScriptedCapture::with_probe(
                    1,
                    16000,
                    vec![vec![0.25; 4000]],
                    Arc::clone(&starts),
                )),
            )
            .expect("ready parakeet starts");
        assert_eq!(starts.load(Ordering::SeqCst), 1, "capture opens once ready");
        assert_eq!(exec.phase(), RecorderPhase::Recording);
        let job = exec.stop().expect("job");
        assert_eq!(job.generation, gen);
        assert_eq!(job.engine_id, "parakeet");
        assert_eq!(job.config["engine"], "parakeet");
        assert!(!job.pcm.is_empty() && job.pcm.len() % 2 == 0);
        // Batch settle, driven as the existing batch tests drive it:
        // the transcript appends exactly once.
        let effects = exec.on_batch_settled(gen, Ok("on device words".into()));
        assert_eq!(
            effects,
            vec![RecorderEffect::AppendText {
                dest: "main".into(),
                text: "on device words".into(),
            }]
        );
        assert_eq!(exec.phase(), RecorderPhase::Idle);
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

    // ─── STT3b streaming executor tests ─────────────────────────────────────

    fn deepgram_snapshot(key_present: bool) -> RecordingSnapshot {
        RecordingSnapshot {
            engine: Some(DictationEngine::Deepgram),
            language: "en".into(),
            custom_base_url: String::new(),
            custom_model: String::new(),
            groq_model: String::new(),
            deepgram_key_present: key_present,
            parakeet_model_ready: false,
            keys_present: vec![],
        }
    }

    /// Records the command channel instead of spawning a backend
    /// session; the test drains it synchronously with `try_recv`.
    struct FakeOpener {
        rx: Option<mpsc::UnboundedReceiver<StreamCmd>>,
        opened: Vec<u64>,
    }

    impl FakeOpener {
        fn new() -> Self {
            Self {
                rx: None,
                opened: Vec::new(),
            }
        }

        fn drain(&mut self) -> Vec<StreamCmd> {
            let mut out = Vec::new();
            let rx = self.rx.as_mut().expect("opener must have opened");
            while let Ok(cmd) = rx.try_recv() {
                out.push(cmd);
            }
            out
        }
    }

    impl StreamingOpener for FakeOpener {
        fn open_stream(&mut self, generation: u64, rx: mpsc::UnboundedReceiver<StreamCmd>) {
            self.opened.push(generation);
            self.rx = Some(rx);
        }
    }

    fn push_payloads(cmds: &[StreamCmd]) -> Vec<Vec<u8>> {
        cmds.iter()
            .filter_map(|c| match c {
                StreamCmd::Push(frame) => Some(frame.clone()),
                _ => None,
            })
            .collect()
    }

    // parity: learnharness/components/dictation.tsx:261-291 — session
    // opens, capture frames flow, then the mic-live connect; stop flushes
    // the tail frame before finishing. Backend law (socket post-start,
    // pre-open queue) is the lh-server driver's, proven in stt_stream.rs.
    #[test]
    fn streaming_frames_flow_before_start_and_tail_before_finish() {
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                &mut opener,
            )
            .expect("streaming start");
        assert_eq!(opener.opened, vec![gen]);
        assert!(exec.is_streaming());
        // No ready-fold in STT3b: Connecting until settle (toggle/stop
        // treat it like Recording; the UI labels both Stop).
        assert_eq!(exec.phase(), RecorderPhase::Connecting);

        let cmds = opener.drain();
        assert_eq!(cmds.len(), 2, "{cmds:?}");
        assert!(matches!(&cmds[0], StreamCmd::Push(f) if f.len() == 4096));
        assert!(matches!(cmds[1], StreamCmd::Start), "{cmds:?}");

        // Reference run through the production pipeline into a recording
        // sink: the streaming payloads must be byte-identical.
        let mut pipeline = CapturePipeline::new(1, 16000);
        let mut reference = RecordingSink::default();
        pipeline.push_interleaved(&vec![0.25f32; 4000], &mut reference);
        pipeline.flush(&mut reference);

        assert!(
            exec.stop().is_none(),
            "streaming stop produces no batch job"
        );
        assert_eq!(exec.phase(), RecorderPhase::Stopping);
        let cmds2 = opener.drain();
        assert_eq!(cmds2.len(), 2, "{cmds2:?}");
        assert!(matches!(&cmds2[0], StreamCmd::Push(f) if f.len() == 1952 * 2));
        assert!(matches!(cmds2[1], StreamCmd::Finish), "{cmds2:?}");

        let mut all = push_payloads(&cmds);
        all.extend(push_payloads(&cmds2));
        assert_eq!(all, reference.frames);

        let effects = exec.on_stream_settled(gen, Ok("final words".into()));
        assert_eq!(
            effects,
            vec![
                RecorderEffect::AppendText {
                    dest: "main".into(),
                    text: "final words".into(),
                },
                // Warm-token effect follows the append for Deepgram runs
                // (the app-level handler refreshes the shared mint).
                RecorderEffect::WarmToken,
            ]
        );
        assert_eq!(exec.phase(), RecorderPhase::Idle);
        assert_eq!(exec.error(), None);
        let effects2 = exec.on_stream_settled(gen, Ok("final words".into()));
        assert!(effects2.is_empty(), "re-settle never appends twice");
    }

    // parity: learnharness/tests/dictation-flow.test.tsx:258 — keyless
    // Deepgram keeps the oracle refusal/deep-link before the mic, and
    // crucially no backend session is opened either.
    #[test]
    fn keyless_deepgram_streaming_refuses_before_mic_and_opens_nothing() {
        let starts = Arc::new(AtomicUsize::new(0));
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let refusal = exec
            .start_streaming(
                deepgram_snapshot(false),
                Box::new(ScriptedCapture::with_probe(
                    1,
                    16000,
                    vec![vec![0.0; 16]],
                    Arc::clone(&starts),
                )),
                &mut opener,
            )
            .expect_err("keyless refusal");
        assert_eq!(refusal.message, ERR_KEYLESS_DEEPGRAM);
        assert!(refusal.setup);
        assert_eq!(starts.load(Ordering::SeqCst), 0, "capture never opens");
        assert!(opener.opened.is_empty(), "no session opens on refusal");
        assert_eq!(exec.phase(), RecorderPhase::Idle);
    }

    // parity: learnharness/tests/dictation-flow.test.tsx:191 — cancel
    // (Esc/navigation gesture: cleanup with no text,
    // dictation.tsx:306) discards; a late settle appends nothing.
    #[test]
    fn streaming_cancel_discards_and_late_settle_is_ignored() {
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                &mut opener,
            )
            .expect("streaming start");
        let _ = opener.drain();
        exec.cancel();
        assert_eq!(exec.phase(), RecorderPhase::Idle);
        assert!(!exec.is_streaming());
        let cmds = opener.drain();
        assert!(
            matches!(cmds.last(), Some(StreamCmd::Cancel)),
            "cancel cmd queued after the capture tail: {cmds:?}"
        );
        let effects = exec.on_stream_settled(gen, Ok("late words".into()));
        assert!(effects.is_empty(), "{effects:?}");
    }

    // parity: learnharness/tests/dictation-flow.test.tsx:215 — terminal
    // streaming failure appends its finalized words and errors; the
    // keyless mint failure is a setup (deep-link) error.
    #[test]
    fn streaming_transport_error_appends_finals_and_keyless_is_setup() {
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
            )
            .expect("streaming start");
        assert!(exec.stop().is_none());
        let effects = exec.on_stream_settled(
            gen,
            Err(DictationTransportError::new(
                "partial words",
                "Deepgram connection lost (1006)",
            )),
        );
        assert_eq!(
            effects[0],
            RecorderEffect::AppendText {
                dest: "main".into(),
                text: "partial words".into(),
            }
        );
        assert_eq!(exec.error(), Some("Deepgram connection lost (1006)"));
        assert!(!exec.error_is_setup());
        assert_eq!(exec.phase(), RecorderPhase::Idle);

        // Keyless mint failure at settle time: setup/deep-link class.
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
            )
            .expect("streaming start");
        assert!(exec.stop().is_none());
        let _ = exec.on_stream_settled(
            gen,
            Err(DictationTransportError::new("", ERR_KEYLESS_DEEPGRAM)),
        );
        assert!(exec.error_is_setup());
    }

    // parity: learnharness/tests/dictation-continuations.test.tsx:98-119 —
    // a submit during recording finishes first: blocked until settle,
    // transcript precedes it; failed speech aborts it (draft retained).
    #[test]
    fn finish_before_submit_blocks_until_settle_then_transcript_precedes() {
        // Batch engine.
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            )
            .expect("start");
        match exec.begin_finish_for_submit() {
            SubmitGate::Wait(Some(job)) => {
                assert_eq!(job.generation, gen);
                assert_eq!(job.engine_id, "groq");
            }
            other => panic!("expected Wait(Some(job)), got {other:?}"),
        }
        assert_eq!(exec.phase(), RecorderPhase::Stopping);
        assert!(!exec.take_pending_submit(), "still gated while stopping");
        let effects = exec.on_batch_settled(gen, Ok("dictated words".into()));
        assert!(effects
            .iter()
            .any(|e| matches!(e, RecorderEffect::AppendText { .. })));
        assert!(exec.take_pending_submit(), "released after settle+append");
        assert!(!exec.take_pending_submit(), "fires exactly once");

        // Streaming engine.
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                &mut opener,
            )
            .expect("streaming start");
        assert_eq!(exec.begin_finish_for_submit(), SubmitGate::Wait(None));
        let cmds = opener.drain();
        assert!(matches!(cmds.last(), Some(StreamCmd::Finish)), "{cmds:?}");
        assert!(!exec.take_pending_submit());
        let effects = exec.on_stream_settled(gen, Ok("streamed words".into()));
        assert!(effects
            .iter()
            .any(|e| matches!(e, RecorderEffect::AppendText { .. })));
        assert!(exec.take_pending_submit());

        // Idle proceeds immediately; empty batch recording too.
        let mut idle = DictationExecutor::new();
        assert_eq!(idle.begin_finish_for_submit(), SubmitGate::Proceed);
        let mut exec = DictationExecutor::new();
        exec.start(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, Vec::new())),
        )
        .expect("start");
        assert_eq!(exec.begin_finish_for_submit(), SubmitGate::Proceed);
        assert_eq!(exec.phase(), RecorderPhase::Idle);
    }

    // parity: learnharness/tests/dictation-continuations.test.tsx:109-119 —
    // failed speech aborts the gated submit; cancel/navigation drops it.
    #[test]
    fn finish_before_submit_aborts_on_failure_and_drops_on_cancel() {
        // Batch failure: no append, gate cleared, error visible.
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            )
            .expect("start");
        assert!(matches!(
            exec.begin_finish_for_submit(),
            SubmitGate::Wait(Some(_))
        ));
        let effects = exec.on_batch_settled(gen, Err("Transcription failed".into()));
        assert!(!effects
            .iter()
            .any(|e| matches!(e, RecorderEffect::AppendText { .. })));
        assert!(!exec.take_pending_submit());
        assert_eq!(exec.error(), Some("Transcription failed"));

        // Streaming transport failure: finals append (draft retains
        // them) but the submit still aborts.
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
            )
            .expect("streaming start");
        assert_eq!(exec.begin_finish_for_submit(), SubmitGate::Wait(None));
        let effects = exec.on_stream_settled(
            gen,
            Err(DictationTransportError::new("partial", "connection lost")),
        );
        assert!(effects
            .iter()
            .any(|e| matches!(e, RecorderEffect::AppendText { .. })));
        assert!(!exec.take_pending_submit(), "failure aborts the submit");

        // Cancel while gated: pending submit dropped, late settle ignored.
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
            )
            .expect("streaming start");
        assert_eq!(exec.begin_finish_for_submit(), SubmitGate::Wait(None));
        exec.cancel();
        assert!(!exec.take_pending_submit());
        let effects = exec.on_stream_settled(gen, Ok("late".into()));
        assert!(effects.is_empty());
        assert!(!exec.take_pending_submit());
    }

    // ─── STT3b integration: production pipeline + real backend handle ──────
    // Fake socket/mint mirror the lh-server stt_stream.rs fakes (that
    // suite owns the driver-level law); here the real
    // DeepgramSessionHandle is driven through StreamingSink + forwarder.
    // Manual trait impls: lh-app has no async-trait dependency.

    enum FakeMsg {
        Text(String),
        Closed(u16),
    }

    #[derive(Default)]
    struct FakeConnState {
        sent_text: Mutex<Vec<String>>,
        sent_binary: Mutex<Vec<Vec<u8>>>,
        closed: Mutex<bool>,
        inbox_tx: Mutex<Option<mpsc::UnboundedSender<FakeMsg>>>,
    }

    impl FakeConnState {
        fn sent_text(&self) -> Vec<String> {
            self.sent_text.lock().unwrap().clone()
        }
        fn sent_binary(&self) -> Vec<Vec<u8>> {
            self.sent_binary.lock().unwrap().clone()
        }
        fn is_closed(&self) -> bool {
            *self.closed.lock().unwrap()
        }
        fn send_final(&self, text: &str) {
            let msg = serde_json::json!({"type": "Results", "is_final": true,
                "channel": {"alternatives": [{"transcript": text}]}})
            .to_string();
            if let Some(tx) = self.inbox_tx.lock().unwrap().as_ref() {
                let _ = tx.send(FakeMsg::Text(msg));
            }
        }
    }

    struct FakeConn {
        state: Arc<FakeConnState>,
        inbox: mpsc::UnboundedReceiver<FakeMsg>,
    }

    impl DeepgramConn for FakeConn {
        fn send_text<'life0, 'life1, 'async_trait>(
            &'life0 mut self,
            text: &'life1 str,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'async_trait>>
        where
            Self: 'async_trait,
            'life0: 'async_trait,
            'life1: 'async_trait,
        {
            Box::pin(async move {
                self.state.sent_text.lock().unwrap().push(text.to_string());
                Ok(())
            })
        }

        fn send_binary<'life0, 'life1, 'async_trait>(
            &'life0 mut self,
            data: &'life1 [u8],
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'async_trait>>
        where
            Self: 'async_trait,
            'life0: 'async_trait,
            'life1: 'async_trait,
        {
            Box::pin(async move {
                self.state.sent_binary.lock().unwrap().push(data.to_vec());
                Ok(())
            })
        }

        fn recv<'life0, 'async_trait>(
            &'life0 mut self,
        ) -> Pin<Box<dyn Future<Output = Option<Result<DeepgramRecv, String>>> + Send + 'async_trait>>
        where
            Self: 'async_trait,
            'life0: 'async_trait,
        {
            Box::pin(async move {
                match self.inbox.recv().await {
                    Some(FakeMsg::Text(t)) => Some(Ok(DeepgramRecv::Message(t))),
                    Some(FakeMsg::Closed(code)) => Some(Ok(DeepgramRecv::Closed(code))),
                    None => None,
                }
            })
        }

        fn close<'life0, 'async_trait>(
            &'life0 mut self,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'async_trait>>
        where
            Self: 'async_trait,
            'life0: 'async_trait,
        {
            Box::pin(async move {
                *self.state.closed.lock().unwrap() = true;
            })
        }
    }

    #[derive(Default)]
    struct FakeSocket {
        conns: Mutex<Vec<Arc<FakeConnState>>>,
        connects: Mutex<Vec<(String, String)>>,
    }

    impl DeepgramSocket for FakeSocket {
        fn connect<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            url: &'life1 str,
            token: &'life2 str,
        ) -> Pin<
            Box<dyn Future<Output = Result<Box<dyn DeepgramConn>, String>> + Send + 'async_trait>,
        >
        where
            Self: 'async_trait,
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
        {
            Box::pin(async move {
                self.connects
                    .lock()
                    .unwrap()
                    .push((url.to_string(), token.to_string()));
                let (tx, rx) = mpsc::unbounded_channel();
                let state = Arc::new(FakeConnState {
                    inbox_tx: Mutex::new(Some(tx)),
                    ..Default::default()
                });
                self.conns.lock().unwrap().push(state.clone());
                Ok(Box::new(FakeConn { state, inbox: rx }) as Box<dyn DeepgramConn>)
            })
        }
    }

    #[derive(Default)]
    struct FakeMint {
        calls: AtomicUsize,
    }

    impl DeepgramMint for FakeMint {
        fn mint<'life0, 'async_trait>(
            &'life0 self,
            _fresh: bool,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'async_trait>>
        where
            Self: 'async_trait,
            'life0: 'async_trait,
        {
            Box::pin(async move {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(format!("tok{n}"))
            })
        }
    }

    async fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
        for _ in 0..2000 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn make_streaming_handle(
        socket: Arc<FakeSocket>,
        mint: Arc<FakeMint>,
    ) -> DeepgramSessionHandle {
        let mut config = DeepgramSessionConfig::new("en", socket, mint);
        config.close_settle = Duration::from_millis(50);
        config.open_timeout = Duration::from_secs(5);
        DeepgramSessionHandle::spawn(config)
    }

    // parity: learnharness/components/dictation-engines.ts:109-116,137-149 —
    // frames queued pre-open flush after the mic-live connect; finish
    // sends CloseStream and settles with the assembled finals.
    #[tokio::test]
    async fn streaming_sink_through_real_handle_to_fake_socket_settles_finals() {
        let socket = Arc::new(FakeSocket::default());
        let mint = Arc::new(FakeMint::default());
        let handle = make_streaming_handle(socket.clone(), mint);
        let (tx, rx) = mpsc::unbounded_channel::<StreamCmd>();
        let (settle_tx, settle_rx) = tokio::sync::oneshot::channel();
        let forwarder = tokio::spawn(run_deepgram_forwarder(rx, handle, move |result| {
            let _ = settle_tx.send(result);
        }));

        let mut sink = StreamingSink::new(tx);
        let mut pipeline = CapturePipeline::new(1, 16000);
        pipeline.push_interleaved(&vec![0.25f32; 4000], &mut sink);
        sink.start();
        wait_until(
            || !socket.conns.lock().unwrap().is_empty(),
            "socket connect",
        )
        .await;
        let conn = socket.conns.lock().unwrap()[0].clone();
        wait_until(|| conn.sent_binary().len() == 1, "pre-open queue flush").await;
        assert_eq!(conn.sent_binary()[0].len(), 4096);

        pipeline.flush(&mut sink);
        wait_until(|| conn.sent_binary().len() == 2, "tail frame").await;
        assert_eq!(conn.sent_binary()[1].len(), 1952 * 2);

        conn.send_final("hello dictated");
        sink.request_finish();
        let settled = settle_rx.await.expect("settle reported once");
        assert_eq!(
            settled.map_err(|f| f.message),
            Ok("hello dictated".to_string())
        );
        forwarder.await.expect("forwarder exits after settle");
        assert!(
            conn.sent_text().iter().any(|t| t.contains("CloseStream")),
            "{:?}",
            conn.sent_text()
        );
        let connects = socket.connects.lock().unwrap().clone();
        assert_eq!(connects.len(), 1);
        assert_eq!(connects[0].1, "tok1");
        assert!(
            connects[0].0.contains("sample_rate=16000"),
            "{}",
            connects[0].0
        );
    }

    // parity: learnharness/components/dictation-engines.ts:150 — cancel
    // resolves nothing deliverable: finals are discarded, no settle.
    #[tokio::test]
    async fn streaming_cancel_through_real_handle_discards_finals() {
        let socket = Arc::new(FakeSocket::default());
        let mint = Arc::new(FakeMint::default());
        let handle = make_streaming_handle(socket.clone(), mint);
        let (tx, rx) = mpsc::unbounded_channel::<StreamCmd>();
        let (settle_tx, mut settle_rx) = tokio::sync::oneshot::channel();
        let forwarder = tokio::spawn(run_deepgram_forwarder(rx, handle, move |result| {
            let _ = settle_tx.send(result);
        }));

        let mut sink = StreamingSink::new(tx);
        let mut pipeline = CapturePipeline::new(1, 16000);
        // 4000 samples: the resampler holds one anchor sample back, so
        // exactly one full 2048 frame is emitted (2048 in -> 2047 out).
        pipeline.push_interleaved(&vec![0.25f32; 4000], &mut sink);
        sink.start();
        wait_until(
            || !socket.conns.lock().unwrap().is_empty(),
            "socket connect",
        )
        .await;
        let conn = socket.conns.lock().unwrap()[0].clone();
        wait_until(|| conn.sent_binary().len() == 1, "first frame").await;
        conn.send_final("discarded words");
        tokio::time::sleep(Duration::from_millis(30)).await;

        sink.request_cancel();
        forwarder.await.expect("forwarder exits on cancel");
        wait_until(|| conn.is_closed(), "socket closed on cancel").await;
        assert!(
            matches!(
                settle_rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Closed)
            ),
            "cancel must not report a settle"
        );
    }

    // ─── STT3c: meter ring + dictation keys ────────────────────────────────

    // parity: learnharness/components/dictation.tsx:337,343 — spec 06 §2.10
    #[test]
    fn meter_ring_starts_zeroed_48_cells_and_tick_appends_scaled_rms() {
        let mut ring = MeterRing::new();
        assert_eq!(ring.levels().len(), METER_CELLS);
        assert!(ring.levels().iter().all(|v| *v == 0.0));
        ring.tick(0.1); // −20 dB → (40/40)… rms_to_meter(0.1) = 0.75
        assert_eq!(ring.levels().len(), METER_CELLS);
        assert!((ring.levels()[METER_CELLS - 1] - 0.75).abs() < 1e-6);
        assert!(ring.levels()[..METER_CELLS - 1].iter().all(|v| *v == 0.0));
    }

    // parity: learnharness/components/dictation.tsx:343 — spec 06 §2.10
    #[test]
    fn meter_ring_tick_shifts_oldest_out_and_reset_zeroes() {
        let mut ring = MeterRing::new();
        ring.tick(0.1);
        for _ in 0..METER_CELLS {
            ring.tick(0.0);
        }
        assert!(
            ring.levels().iter().all(|v| *v == 0.0),
            "oldest shifted out"
        );
        ring.tick(1.0);
        assert_eq!(ring.levels()[METER_CELLS - 1], 1.0);
        ring.reset();
        assert!(ring.levels().iter().all(|v| *v == 0.0));
        assert_eq!(ring.levels().len(), METER_CELLS);
    }

    // parity: learnharness/components/dictation.tsx:374 — spec 06 §2.10
    #[test]
    fn meter_cell_height_matches_oracle_bar_formula() {
        assert_eq!(meter_cell_height_px(0.0), 2.0);
        assert_eq!(meter_cell_height_px(0.5), 9.0);
        assert_eq!(meter_cell_height_px(1.0), 16.0);
    }

    // parity: learnharness/components/dictation.tsx:340-345 — spec 06 §2.10
    #[test]
    fn executor_meter_tick_polls_sink_rms_and_resets_on_activate() {
        let mut exec = DictationExecutor::new();
        // Idle tick is a no-op (oracle interval exists only while active).
        exec.meter_tick();
        assert!(exec.meter_levels().iter().all(|v| *v == 0.0));

        exec.start(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
        )
        .expect("start");
        exec.meter_tick();
        let last = exec.meter_levels()[METER_CELLS - 1];
        assert!(
            last > 0.9 && last <= 1.0,
            "0.25 RMS ≈ −12 dB → level {last}"
        );

        // A fresh activation resets the ring (oracle: setLevels on active).
        exec.cancel();
        exec.start(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
        )
        .expect("restart");
        assert!(exec.meter_levels().iter().all(|v| *v == 0.0));
    }

    // parity: learnharness/src/core/keyboard.ts:62 — spec 06 §2.10
    #[test]
    fn dictation_key_action_mod_d_toggles_with_ctrl_or_platform() {
        assert_eq!(
            dictation_key_action("d", true, false, false),
            DictationKeyAction::Toggle
        );
        assert_eq!(
            dictation_key_action("d", false, true, false),
            DictationKeyAction::Toggle
        );
        // Case-insensitive (shifted layouts report "D"); typing surface
        // does not swallow mod chords in the oracle either.
        assert_eq!(
            dictation_key_action("D", true, false, true),
            DictationKeyAction::Toggle
        );
        assert_eq!(
            dictation_key_action("d", true, false, true),
            DictationKeyAction::Toggle
        );
    }

    // parity: learnharness/components/keyboard-shortcuts.tsx:120 — spec 06 §2.10
    #[test]
    fn dictation_key_action_plain_keys_are_not_ours() {
        assert_eq!(
            dictation_key_action("d", false, false, false),
            DictationKeyAction::None
        );
        assert_eq!(
            dictation_key_action("d", false, false, true),
            DictationKeyAction::None
        );
        assert_eq!(
            dictation_key_action("x", true, false, true),
            DictationKeyAction::None
        );
        assert_eq!(
            dictation_key_action("enter", false, false, true),
            DictationKeyAction::None
        );
    }

    // parity: learnharness/components/keyboard-shortcuts.tsx:105 — spec 06 §2.10
    #[test]
    fn dictation_key_action_esc_cancels_only_while_active() {
        assert_eq!(
            dictation_key_action("escape", false, false, true),
            DictationKeyAction::Cancel
        );
        assert_eq!(
            dictation_key_action("escape", false, false, false),
            DictationKeyAction::None,
            "idle Esc keeps its other owners (settings close etc.)"
        );
    }

    // ─── DICTREAD: reading-thinking destination + claim ───────────────────

    // parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
    #[test]
    fn dictread_destination_selection_follows_reveal_pending_claim() {
        // Reveal-pending teach check: the reading field owns speech.
        assert_eq!(
            destination_for_reveal_pending(true),
            DictationDestination::QuestionReading
        );
        // Revealed (or no draft at all): today's composer destination.
        assert_eq!(
            destination_for_reveal_pending(false),
            DictationDestination::Composer
        );
        // Machine ids round-trip; composer keeps the legacy "main".
        assert_eq!(DictationDestination::Composer.id(), "main");
        assert_eq!(
            DictationDestination::QuestionReading.id(),
            "question-reading"
        );
        assert_eq!(
            DictationDestination::from_machine_id(Some("question-reading")),
            DictationDestination::QuestionReading
        );
        assert_eq!(
            DictationDestination::from_machine_id(Some("main")),
            DictationDestination::Composer
        );
        assert_eq!(
            DictationDestination::from_machine_id(None),
            DictationDestination::Composer
        );
    }

    // parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
    #[test]
    fn dictread_reading_destination_settle_appends_to_reading_id() {
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionReading,
            )
            .expect("start");
        assert_eq!(exec.destination(), DictationDestination::QuestionReading);
        let job = exec.stop().expect("job");
        assert_eq!(job.generation, gen);
        let effects = exec.on_batch_settled(gen, Ok("dictated thought".into()));
        assert_eq!(
            effects,
            vec![RecorderEffect::AppendText {
                dest: "question-reading".into(),
                text: "dictated thought".into(),
            }],
            "settle appends to the destination captured at start"
        );
        // The settle-time insert joins into the reading field's current
        // text with the same join law as the composer insert.
        assert_eq!(
            join_dictation("typed while reading", "dictated thought"),
            "typed while reading dictated thought"
        );
    }

    // parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
    #[test]
    fn dictread_reading_destination_streaming_settle_keeps_reading_id() {
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming_with_destination(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
                DictationDestination::QuestionReading,
            )
            .expect("streaming start");
        assert_eq!(exec.destination(), DictationDestination::QuestionReading);
        assert!(exec.stop().is_none());
        let effects = exec.on_stream_settled(gen, Ok("streamed thought".into()));
        assert_eq!(
            effects[0],
            RecorderEffect::AppendText {
                dest: "question-reading".into(),
                text: "streamed thought".into(),
            }
        );
    }

    // parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
    #[test]
    fn dictread_reveal_gate_waits_only_for_reading_runs() {
        // Idle → reveal immediately (today's behavior), nothing gated.
        let mut idle = DictationExecutor::new();
        assert_eq!(idle.begin_finish_for_reveal(), RevealGate::Proceed);
        assert!(!idle.take_pending_reveal());

        // Active reading run → finish first: gated until settle, then
        // the reveal fires exactly once (after the append at settle).
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionReading,
            )
            .expect("start");
        match exec.begin_finish_for_reveal() {
            RevealGate::Wait(Some(job)) => assert_eq!(job.generation, gen),
            other => panic!("expected Wait(Some(job)), got {other:?}"),
        }
        assert_eq!(exec.phase(), RecorderPhase::Stopping);
        assert!(!exec.take_pending_reveal(), "still gated while stopping");
        let effects = exec.on_batch_settled(gen, Ok("spoken thought".into()));
        assert!(effects.iter().any(
            |e| matches!(e, RecorderEffect::AppendText { dest, .. } if dest == "question-reading")
        ));
        assert!(exec.take_pending_reveal(), "released after settle+append");
        assert!(!exec.take_pending_reveal(), "fires exactly once");

        // Failed settle aborts the gated reveal (oracle reject arm).
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionReading,
            )
            .expect("start");
        assert!(matches!(
            exec.begin_finish_for_reveal(),
            RevealGate::Wait(Some(_))
        ));
        let _ = exec.on_batch_settled(gen, Err("Transcription failed".into()));
        assert!(!exec.take_pending_reveal(), "failure must not reveal");

        // Cancel while gated drops the reveal; late settle ignored.
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionReading,
            )
            .expect("start");
        assert!(matches!(
            exec.begin_finish_for_reveal(),
            RevealGate::Wait(Some(_))
        ));
        exec.cancel();
        assert!(!exec.take_pending_reveal());
        assert!(exec.on_batch_settled(gen, Ok("late".into())).is_empty());
        assert!(!exec.take_pending_reveal());

        // Empty reading recording settles synchronously → reveal now.
        let mut exec = DictationExecutor::new();
        exec.start_with_destination(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, Vec::new())),
            DictationDestination::QuestionReading,
        )
        .expect("start");
        assert_eq!(exec.begin_finish_for_reveal(), RevealGate::Proceed);
        assert_eq!(exec.phase(), RecorderPhase::Idle);
    }

    // parity: learnharness/components/chat.tsx:2951-2972 — spec 06 §2.10
    #[test]
    fn dictread_gates_ignore_wrong_destination_runs() {
        // Reveal gate vs a composer run: proceed at once, run untouched.
        let mut exec = DictationExecutor::new();
        exec.start(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
        )
        .expect("composer start");
        assert_eq!(exec.begin_finish_for_reveal(), RevealGate::Proceed);
        assert_eq!(
            exec.phase(),
            RecorderPhase::Recording,
            "wrong-destination finish never stops the run"
        );
        assert!(!exec.take_pending_reveal());

        // Submit gate vs a reading run: proceed at once, run untouched.
        let mut exec = DictationExecutor::new();
        exec.start_with_destination(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            DictationDestination::QuestionReading,
        )
        .expect("reading start");
        assert_eq!(exec.begin_finish_for_submit(), SubmitGate::Proceed);
        assert_eq!(exec.phase(), RecorderPhase::Recording);
        assert!(!exec.take_pending_submit());
    }

    // ─── DICTDOCK: post-reveal dock destinations ─────────────────────────

    // parity: learnharness/components/question-dock.tsx:487-513 — spec 06 §2.10
    #[test]
    fn dictdock_destination_selection_matrix() {
        // Reveal-pending: the reading field owns speech in BOTH modes
        // (claim={revealPending}, chat.tsx:2967 beats the dock claim,
        // chat.tsx:3004).
        assert_eq!(
            destination_for_question_state(true, false),
            DictationDestination::QuestionReading
        );
        assert_eq!(
            destination_for_question_state(true, true),
            DictationDestination::QuestionReading
        );
        // Revealed / never-reveal draft: the dock reclaims, mode-keyed
        // (question-dock.tsx:498-506): text → answer, select → thinking.
        assert_eq!(
            destination_for_question_state(false, true),
            DictationDestination::QuestionAnswer
        );
        assert_eq!(
            destination_for_question_state(false, false),
            DictationDestination::QuestionThinking
        );
        // Machine ids round-trip (RecorderMachine string-id contract);
        // the no-draft composer arm lives at the toggle site.
        assert_eq!(
            DictationDestination::QuestionThinking.id(),
            "question-thinking"
        );
        assert_eq!(DictationDestination::QuestionAnswer.id(), "question-answer");
        assert_eq!(
            DictationDestination::from_machine_id(Some("question-thinking")),
            DictationDestination::QuestionThinking
        );
        assert_eq!(
            DictationDestination::from_machine_id(Some("question-answer")),
            DictationDestination::QuestionAnswer
        );
    }

    // parity: learnharness/components/question-dock.tsx:487-513 — spec 06 §2.10
    #[test]
    fn dictdock_thinking_destination_settle_appends_to_thinking_id() {
        // Batch: the settle appends to the destination captured at start.
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionThinking,
            )
            .expect("start");
        assert_eq!(exec.destination(), DictationDestination::QuestionThinking);
        let job = exec.stop().expect("job");
        assert_eq!(job.generation, gen);
        let effects = exec.on_batch_settled(gen, Ok("dictated reasoning".into()));
        assert_eq!(
            effects,
            vec![RecorderEffect::AppendText {
                dest: "question-thinking".into(),
                text: "dictated reasoning".into(),
            }]
        );
        assert_eq!(
            join_dictation("typed reasoning", "dictated reasoning"),
            "typed reasoning dictated reasoning"
        );

        // Streaming: the dock id survives the stream settle too.
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming_with_destination(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
                DictationDestination::QuestionThinking,
            )
            .expect("streaming start");
        assert_eq!(exec.destination(), DictationDestination::QuestionThinking);
        assert!(exec.stop().is_none());
        let effects = exec.on_stream_settled(gen, Ok("streamed reasoning".into()));
        assert_eq!(
            effects[0],
            RecorderEffect::AppendText {
                dest: "question-thinking".into(),
                text: "streamed reasoning".into(),
            }
        );
    }

    // parity: learnharness/components/question-dock.tsx:487-513 — spec 06 §2.10
    #[test]
    fn dictdock_answer_destination_settle_appends_to_answer_id() {
        // Batch.
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionAnswer,
            )
            .expect("start");
        assert_eq!(exec.destination(), DictationDestination::QuestionAnswer);
        let job = exec.stop().expect("job");
        assert_eq!(job.generation, gen);
        let effects = exec.on_batch_settled(gen, Ok("dictated answer".into()));
        assert_eq!(
            effects,
            vec![RecorderEffect::AppendText {
                dest: "question-answer".into(),
                text: "dictated answer".into(),
            }]
        );

        // Streaming.
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming_with_destination(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
                DictationDestination::QuestionAnswer,
            )
            .expect("streaming start");
        assert_eq!(exec.destination(), DictationDestination::QuestionAnswer);
        assert!(exec.stop().is_none());
        let effects = exec.on_stream_settled(gen, Ok("streamed answer".into()));
        assert_eq!(
            effects[0],
            RecorderEffect::AppendText {
                dest: "question-answer".into(),
                text: "streamed answer".into(),
            }
        );
    }

    // parity: learnharness/components/question-dock.tsx:547-559 — spec 06 §2.10
    #[test]
    fn dictdock_question_submit_gate_waits_only_for_its_dock_destination() {
        // Own destination (thinking, batch): finish first, gated until
        // settle, released exactly once as a QUESTION submit.
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionThinking,
            )
            .expect("start");
        match exec.begin_finish_for_question_submit(DictationDestination::QuestionThinking) {
            SubmitGate::Wait(Some(job)) => assert_eq!(job.generation, gen),
            other => panic!("expected Wait(Some(job)), got {other:?}"),
        }
        assert_eq!(exec.phase(), RecorderPhase::Stopping);
        assert!(
            exec.pending_submit_is_question(),
            "gated as question submit"
        );
        assert!(!exec.take_pending_submit(), "still gated while stopping");
        let effects = exec.on_batch_settled(gen, Ok("spoken reasoning".into()));
        assert!(effects.iter().any(
            |e| matches!(e, RecorderEffect::AppendText { dest, .. } if dest == "question-thinking")
        ));
        assert!(exec.take_pending_submit(), "released after settle+append");
        assert!(!exec.take_pending_submit(), "fires exactly once");
        assert!(!exec.pending_submit_is_question());

        // Own destination (answer, streaming): Wait(None), same release.
        let mut exec = DictationExecutor::new();
        let mut opener = FakeOpener::new();
        let gen = exec
            .start_streaming_with_destination(
                deepgram_snapshot(true),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 2048]])),
                &mut opener,
                DictationDestination::QuestionAnswer,
            )
            .expect("streaming start");
        assert_eq!(
            exec.begin_finish_for_question_submit(DictationDestination::QuestionAnswer),
            SubmitGate::Wait(None)
        );
        assert!(exec.pending_submit_is_question());
        let effects = exec.on_stream_settled(gen, Ok("spoken answer".into()));
        assert!(effects.iter().any(
            |e| matches!(e, RecorderEffect::AppendText { dest, .. } if dest == "question-answer")
        ));
        assert!(exec.take_pending_submit());

        // Failed settle aborts the gated question submit (draft kept).
        let mut exec = DictationExecutor::new();
        let gen = exec
            .start_with_destination(
                groq_snapshot(),
                Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
                DictationDestination::QuestionAnswer,
            )
            .expect("start");
        assert!(matches!(
            exec.begin_finish_for_question_submit(DictationDestination::QuestionAnswer),
            SubmitGate::Wait(Some(_))
        ));
        let _ = exec.on_batch_settled(gen, Err("Transcription failed".into()));
        assert!(!exec.take_pending_submit(), "failure must not submit");
        assert!(!exec.pending_submit_is_question());
    }

    // parity: learnharness/components/question-dock.tsx:547-559 — spec 06 §2.10
    #[test]
    fn dictdock_submit_gates_ignore_wrong_destination_runs_both_directions() {
        // Composer run vs the QUESTION submit gate: proceed at once,
        // run untouched (finishFor wrong-destination law).
        let mut exec = DictationExecutor::new();
        exec.start(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
        )
        .expect("composer start");
        assert_eq!(
            exec.begin_finish_for_question_submit(DictationDestination::QuestionThinking),
            SubmitGate::Proceed
        );
        assert_eq!(exec.phase(), RecorderPhase::Recording, "run untouched");
        assert!(!exec.take_pending_submit());
        assert!(!exec.pending_submit_is_question());

        // Dock (thinking) run vs the COMPOSER submit gate: proceed at
        // once, run untouched — the symmetric direction.
        let mut exec = DictationExecutor::new();
        exec.start_with_destination(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            DictationDestination::QuestionThinking,
        )
        .expect("thinking start");
        assert_eq!(exec.begin_finish_for_submit(), SubmitGate::Proceed);
        assert_eq!(exec.phase(), RecorderPhase::Recording, "run untouched");
        assert!(!exec.take_pending_submit());

        // Dock (answer) run vs the composer gate; reading run vs the
        // question gate (already pinned for composer, now both dock
        // flavours): proceed untouched.
        let mut exec = DictationExecutor::new();
        exec.start_with_destination(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            DictationDestination::QuestionAnswer,
        )
        .expect("answer start");
        assert_eq!(exec.begin_finish_for_submit(), SubmitGate::Proceed);
        assert_eq!(exec.phase(), RecorderPhase::Recording);

        let mut exec = DictationExecutor::new();
        exec.start_with_destination(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            DictationDestination::QuestionReading,
        )
        .expect("reading start");
        assert_eq!(
            exec.begin_finish_for_question_submit(DictationDestination::QuestionThinking),
            SubmitGate::Proceed
        );
        assert_eq!(exec.phase(), RecorderPhase::Recording);

        // The reveal gate is unchanged: a dock run never blocks (or is
        // stopped by) a reveal — only reading runs gate the reveal.
        let mut exec = DictationExecutor::new();
        exec.start_with_destination(
            groq_snapshot(),
            Box::new(ScriptedCapture::new(1, 16000, vec![vec![0.25; 4000]])),
            DictationDestination::QuestionThinking,
        )
        .expect("thinking start");
        assert_eq!(exec.begin_finish_for_reveal(), RevealGate::Proceed);
        assert_eq!(exec.phase(), RecorderPhase::Recording, "run untouched");
        assert!(!exec.take_pending_reveal());
    }
}

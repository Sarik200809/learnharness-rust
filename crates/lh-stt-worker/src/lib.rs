//! Parakeet inference worker: framed-stdio decode loop over the official
//! `sherpa-onnx` crate. This is the ONLY module that loads sherpa
//! (TS parity: `learnharness/src/server/local-stt/worker.cjs:1-2`).
//!
//! Protocol (process-private, spike §4.1 — binary pipe framing replaces
//! Node IPC; not a wire/on-disk deviation):
//! - request: `u32le len | u64le id | u8 kind=1 | u32le pcm_len | pcm s16le`
//! - reply:   `u32le len | u64le id | u8 status (0 ok / 1 error) | utf8`
//! (`len` counts the bytes after the length field itself.)
//!
//! parity: `learnharness/src/server/local-stt/worker.cjs:38-58` (audible
//! gate + split + trimmed join), `.../split.cjs:33-38` (s16→f32 — the
//! pure pieces live in `lh_core::dictation`), `.../worker.cjs:13-36`
//! (lazy recognizer, cache cleared on create failure) — design:
//! `spec/spikes/parakeet.md` §1.4, §3.1, §4.1.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use lh_core::dictation::{
    audible_range, pcm16_to_f32, split_at_quiet_points, DICTATION_MAX_PCM_BYTES,
    DICTATION_SAMPLE_RATE,
};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};

/// Request kind byte: transcribe. (Only kind today; the supervisor and
/// worker are the same binary version, shipped together.)
pub const REQUEST_KIND_TRANSCRIBE: u8 = 1;
/// Reply status: payload is the transcript text.
pub const STATUS_OK: u8 = 0;
/// Reply status: payload is a fixed failure string.
pub const STATUS_ERROR: u8 = 1;

/// TS `worker.cjs:45` size refusal, also the supervisor's TS
/// `runtime.ts:134` string.
pub const INVALID_AUDIO_SIZE: &str = "Invalid on-device audio size";
/// Recognizer creation failed for the model dir. TS creation failures
/// surface the sherpa JS exception; the Rust worker returns a fixed
/// string (spike §9 candidate 3 — user-visible only through the
/// supervisor's generic-502 mapping).
pub const MODEL_LOAD_FAILED: &str = "On-device speech model could not be loaded";

/// Largest legitimate frame payload: request header (8+1+4) + the
/// ten-minute PCM cap (`worker.cjs:7` MAX_BYTES = 19_200_000).
const MAX_FRAME_LEN: usize = 13 + DICTATION_MAX_PCM_BYTES;

// ─── Framing ────────────────────────────────────────────────────────────────

/// Encode one transcribe request frame (length prefix included).
/// TS parity is behavioural only — TS sends `{id, type, dir, pcm}` over
/// Node IPC (`runtime.ts:118`); the dir travels via argv here (§4.1).
pub fn encode_request_frame(id: u64, pcm: &[i16]) -> Vec<u8> {
    let pcm_len = pcm.len() * 2;
    let mut out = Vec::with_capacity(4 + 13 + pcm_len);
    out.extend_from_slice(&((13 + pcm_len) as u32).to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.push(REQUEST_KIND_TRANSCRIBE);
    out.extend_from_slice(&(pcm_len as u32).to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Encode one reply frame (length prefix included). `status` is
/// [`STATUS_OK`] or [`STATUS_ERROR`].
pub fn encode_reply_frame(id: u64, status: u8, payload: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 9 + payload.len());
    out.extend_from_slice(&((9 + payload.len()) as u32).to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.push(status);
    out.extend_from_slice(payload.as_bytes());
    out
}

/// Why a request payload could not be decoded. `Reply` means the frame
/// was structurally sound enough to trust the id (answer it with an
/// error frame, TS `worker.cjs:67-72`); `Fatal` means the byte stream
/// itself is untrustworthy (exit — the supervisor respawns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// Too short to even hold the id, or a length field that disagrees
    /// with the frame: the stream is corrupt.
    Fatal(String),
    /// Answer this id with an error reply carrying `message`.
    Reply { id: u64, message: String },
}

/// A decoded transcribe request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRequest {
    pub id: u64,
    pub pcm: Vec<i16>,
}

/// Parse a request payload (the `len` bytes after the length prefix).
pub fn parse_request(payload: &[u8]) -> Result<ParsedRequest, RequestError> {
    if payload.len() < 8 {
        return Err(RequestError::Fatal(format!(
            "request payload too short: {} bytes",
            payload.len()
        )));
    }
    let id = u64::from_le_bytes([
        payload[0], payload[1], payload[2], payload[3], payload[4], payload[5], payload[6],
        payload[7],
    ]);
    if payload.len() < 13 {
        return Err(RequestError::Fatal(format!(
            "request payload too short: {} bytes",
            payload.len()
        )));
    }
    let kind = payload[8];
    let pcm_len = u32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]) as usize;
    if kind != REQUEST_KIND_TRANSCRIBE || pcm_len != payload.len() - 13 || pcm_len % 2 != 0 {
        return Err(RequestError::Reply {
            id,
            message: INVALID_AUDIO_SIZE.to_string(),
        });
    }
    let bytes = &payload[13..];
    let mut pcm = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        pcm.push(i16::from_le_bytes([pair[0], pair[1]]));
    }
    Ok(ParsedRequest { id, pcm })
}

/// Read one framed payload. `Ok(None)` is a clean EOF exactly at a
/// frame boundary (supervisor hangup → exit 0, TS `worker.cjs:77`).
/// A partial length, an over-cap length, or a truncated payload is a
/// corrupt stream → `Err`, and the caller exits non-zero. Chosen law,
/// pinned by tests: framing corruption exits; payload-level refusals
/// (bad kind, size) get an error reply.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut len_buf = [0u8; 4];
    match read_exact_or_eof(reader, &mut len_buf)? {
        false => return Ok(None),
        true => {}
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        return Err(format!("frame length {len} exceeds cap {MAX_FRAME_LEN}"));
    }
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| format!("truncated frame payload: {e}"))?;
    Ok(Some(payload))
}

/// Read exactly `buf`, distinguishing a clean EOF before the first
/// byte (`Ok(false)`) from a partial read (`Err`).
fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool, String> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(false);
                }
                return Err("truncated frame length".to_string());
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("reading frame length: {e}")),
        }
    }
    Ok(true)
}

// ─── Recognizer + decode ────────────────────────────────────────────────────

/// Build the offline recognizer config for `dir`. TS:
/// `worker.cjs:16-30` — feat 16 kHz/80-dim, transducer
/// encoder/decoder/joiner + tokens, `numThreads: 2`, provider `cpu`,
/// `modelType: "nemo_transducer"`, debug off.
fn recognizer_config(dir: &Path) -> OfflineRecognizerConfig {
    let mut config = OfflineRecognizerConfig::default();
    config.feat_config.sample_rate = DICTATION_SAMPLE_RATE as i32;
    config.feat_config.feature_dim = 80;
    config.model_config.transducer = OfflineTransducerModelConfig {
        encoder: Some(join_lossy(dir, "encoder.int8.onnx")),
        decoder: Some(join_lossy(dir, "decoder.int8.onnx")),
        joiner: Some(join_lossy(dir, "joiner.int8.onnx")),
    };
    config.model_config.tokens = Some(join_lossy(dir, "tokens.txt"));
    config.model_config.num_threads = 2;
    config.model_config.provider = Some("cpu".to_string());
    config.model_config.model_type = Some("nemo_transducer".to_string());
    config.model_config.debug = false;
    config
}

fn join_lossy(dir: &Path, name: &str) -> String {
    dir.join(name).to_string_lossy().into_owned()
}

/// Lazily create and cache the recognizer for the (fixed) argv model
/// dir. TS `recognizerFor` (`worker.cjs:13-36`): creation failure
/// clears the cache — here the cache simply stays empty, so the next
/// range/request retries creation. Returns `None` on create failure
/// (sherpa's clean `None`, never a panic).
fn recognizer_for<'a>(
    cache: &'a mut Option<OfflineRecognizer>,
    dir: &Path,
) -> Option<&'a OfflineRecognizer> {
    if cache.is_none() {
        *cache = OfflineRecognizer::create(&recognizer_config(dir));
    }
    cache.as_ref()
}

/// Transcribe one clip of s16 samples at 16 kHz. TS `transcribe`
/// (`worker.cjs:44-58`): the ≤600 s ceiling is re-checked worker-side,
/// samples convert by /32768 (`split.cjs:33-38`), the clip splits at
/// quiet points (`split.cjs:6-31`), inaudible ranges are skipped
/// (`worker.cjs:8-10,38-42`), surviving range texts are trimmed and
/// joined with single spaces.
pub fn transcribe_pcm(
    model_dir: &Path,
    pcm: &[i16],
    cache: &mut Option<OfflineRecognizer>,
) -> Result<String, String> {
    if pcm.len() * 2 > DICTATION_MAX_PCM_BYTES {
        return Err(INVALID_AUDIO_SIZE.to_string());
    }
    let samples = pcm16_to_f32(pcm);
    let ranges = split_at_quiet_points(pcm);
    let mut parts: Vec<String> = Vec::new();
    for (start, end) in ranges {
        if !audible_range(&samples, start, end) {
            continue;
        }
        let recognizer =
            recognizer_for(cache, model_dir).ok_or_else(|| MODEL_LOAD_FAILED.to_string())?;
        let stream = recognizer.create_stream();
        stream.accept_waveform(DICTATION_SAMPLE_RATE as i32, &samples[start..end]);
        recognizer.decode(&stream);
        let text = match stream.get_result() {
            Some(result) => result.text.trim().to_string(),
            None => String::new(),
        };
        if !text.is_empty() {
            parts.push(text);
        }
    }
    Ok(parts.join(" "))
}

// ─── Worker loop ────────────────────────────────────────────────────────────

/// The worker loop: framed requests in, framed replies out, flushed
/// after every reply. Returns the process exit code: 0 on clean EOF
/// at a frame boundary or a drained stream (TS `worker.cjs:77`), 1 on
/// framing corruption or a failed reply write (TS `worker.cjs:62`:
/// send error → exit 1).
pub fn run_worker<R: Read, W: Write>(mut input: R, mut out: W, model_dir: &Path) -> i32 {
    let mut cache: Option<OfflineRecognizer> = None;
    loop {
        let payload = match read_frame(&mut input) {
            Ok(Some(payload)) => payload,
            Ok(None) => {
                let _ = out.flush();
                return 0;
            }
            Err(_) => return 1,
        };
        let (id, status, text) = match parse_request(&payload) {
            Ok(req) => match transcribe_pcm(model_dir, &req.pcm, &mut cache) {
                Ok(text) => (req.id, STATUS_OK, text),
                Err(message) => (req.id, STATUS_ERROR, message),
            },
            Err(RequestError::Reply { id, message }) => (id, STATUS_ERROR, message),
            Err(RequestError::Fatal(_)) => return 1,
        };
        if out
            .write_all(&encode_reply_frame(id, status, &text))
            .is_err()
        {
            return 1;
        }
        if out.flush().is_err() {
            return 1;
        }
    }
}

/// The model dir from argv[1] (fixed for the child's life; the
/// supervisor respawns on change — spike §4.1). `None` when absent.
pub fn model_dir_arg<I: IntoIterator<Item = String>>(args: I) -> Option<PathBuf> {
    args.into_iter().nth(1).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // Golden request frame: id 7, samples [1, -2, 256].
    // len=19 | id=7 | kind=1 | pcm_len=6 | 01 00 | FE FF | 00 01
    const GOLDEN_REQUEST: [u8; 23] = [
        19, 0, 0, 0, //
        7, 0, 0, 0, 0, 0, 0, 0, //
        1, //
        6, 0, 0, 0, //
        1, 0, 0xFE, 0xFF, 0x00, 0x01,
    ];
    // Golden reply frame: id 7, ok, "hi". len=11 | id | status 0 | hi
    const GOLDEN_REPLY: [u8; 15] = [
        11, 0, 0, 0, //
        7, 0, 0, 0, 0, 0, 0, 0, //
        0, b'h', b'i',
    ];

    #[test]
    fn request_frame_golden_bytes() {
        assert_eq!(encode_request_frame(7, &[1, -2, 256]), GOLDEN_REQUEST);
        let parsed = parse_request(&GOLDEN_REQUEST[4..]).unwrap();
        assert_eq!(parsed.id, 7);
        assert_eq!(parsed.pcm, [1, -2, 256]);
    }

    #[test]
    fn reply_frame_golden_bytes() {
        assert_eq!(encode_reply_frame(7, STATUS_OK, "hi"), GOLDEN_REPLY);
    }

    #[test]
    fn bad_kind_gets_reply_error_not_fatal() {
        let mut frame = GOLDEN_REQUEST.to_vec();
        frame[12] = 9; // kind byte
        assert_eq!(
            parse_request(&frame[4..]),
            Err(RequestError::Reply {
                id: 7,
                message: INVALID_AUDIO_SIZE.to_string(),
            })
        );
    }

    #[test]
    fn short_payload_is_fatal() {
        assert!(matches!(
            parse_request(&[1, 2, 3]),
            Err(RequestError::Fatal(_))
        ));
        assert!(matches!(
            parse_request(&[7, 0, 0, 0, 0, 0, 0, 0, 1]),
            Err(RequestError::Fatal(_))
        ));
    }

    #[test]
    fn read_frame_clean_eof_partial_and_oversize() {
        let empty: &[u8] = &[];
        let mut cur = Cursor::new(empty);
        assert_eq!(read_frame(&mut cur), Ok(None));

        let partial: &[u8] = &[5, 0];
        let mut cur = Cursor::new(partial);
        assert!(read_frame(&mut cur).is_err());

        let truncated: &[u8] = &[10, 0, 0, 0, 1, 2, 3];
        let mut cur = Cursor::new(truncated);
        assert!(read_frame(&mut cur).is_err());

        let mut huge = Vec::new();
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        let mut cur = Cursor::new(&huge[..]);
        assert!(read_frame(&mut cur).is_err());
    }

    fn loud_clip() -> Vec<i16> {
        // 1 s at peak 12000/32768 — comfortably audible (worker.cjs:9-10).
        vec![12_000; 16_000]
    }

    // parity: worker.cjs:32-34 (create failure clears cache) — a bogus
    // model dir yields the fixed error, no panic, cache stays empty.
    #[test]
    fn recognizer_create_failure_is_error_reply_not_panic() {
        let mut cache = None;
        let err = transcribe_pcm(
            Path::new("/nonexistent-lh-model-dir"),
            &loud_clip(),
            &mut cache,
        )
        .unwrap_err();
        assert_eq!(err, MODEL_LOAD_FAILED);
        assert!(cache.is_none());
    }

    // parity: worker.cjs:38-42 — silent/short ranges never touch the
    // recognizer, so even a bogus dir transcribes to "".
    #[test]
    fn inaudible_clip_skips_recognizer_entirely() {
        let mut cache = None;
        let silent = vec![0i16; 16_000];
        assert_eq!(
            transcribe_pcm(Path::new("/nonexistent-lh-model-dir"), &silent, &mut cache),
            Ok(String::new())
        );
        assert!(cache.is_none());
        let short = vec![12_000i16; 100];
        assert_eq!(
            transcribe_pcm(Path::new("/nonexistent-lh-model-dir"), &short, &mut cache),
            Ok(String::new())
        );
    }

    // Worker loop over in-memory streams: bogus dir → error reply
    // frame; clean EOF after it → exit 0 with no further output.
    #[test]
    fn run_worker_bogus_dir_replies_error_then_eof_exits_0() {
        let mut input = encode_request_frame(42, &loud_clip());
        input.extend_from_slice(&encode_request_frame(43, &[1, 2, 3]));
        let mut out: Vec<u8> = Vec::new();
        let code = run_worker(
            Cursor::new(input),
            &mut out,
            Path::new("/nonexistent-lh-model-dir"),
        );
        assert_eq!(code, 0);
        let mut cur = Cursor::new(&out[..]);
        let first = read_frame(&mut cur).unwrap().unwrap();
        let id = u64::from_le_bytes(first[0..8].try_into().unwrap());
        assert_eq!(id, 42);
        assert_eq!(first[8], STATUS_ERROR);
        assert_eq!(&first[9..], MODEL_LOAD_FAILED.as_bytes());
        // Second request is inaudible-short: ok reply with empty text.
        let second = read_frame(&mut cur).unwrap().unwrap();
        assert_eq!(second[8], STATUS_OK);
        assert_eq!(second.len(), 9);
        assert_eq!(read_frame(&mut cur), Ok(None));
    }

    #[test]
    fn run_worker_empty_input_exits_0_silently() {
        let mut out: Vec<u8> = Vec::new();
        let code = run_worker(Cursor::new(Vec::new()), &mut out, Path::new("/anywhere"));
        assert_eq!(code, 0);
        assert!(out.is_empty());
    }

    #[test]
    fn run_worker_corrupt_framing_exits_1() {
        let mut out: Vec<u8> = Vec::new();
        let code = run_worker(
            Cursor::new(vec![0xFF, 0xFF, 0xFF, 0xFF]),
            &mut out,
            Path::new("/anywhere"),
        );
        assert_eq!(code, 1);
    }

    #[test]
    fn model_dir_arg_takes_second_arg() {
        assert_eq!(
            model_dir_arg(["lh-stt-worker".into(), "/models/x".into()]),
            Some(PathBuf::from("/models/x"))
        );
        assert_eq!(model_dir_arg(["lh-stt-worker".into()]), None);
    }

    // Env-gated real-model decode (spike §6): never runs in CI.
    // Manual run:
    //   LH_PARAKEET_MODEL_DIR=<downloaded model dir> \
    //   LH_PARAKEET_WAV_PATH=<16kHz (or any-rate) mono s16 wav> \
    //   cargo test -p lh-stt-worker -- --ignored
    // The pinned-repo fixture is test_wavs/en.wav (24 kHz per spike
    // §3.4 — sherpa resamples in the probe; here the test resamples
    // linearly to the worker's 16 kHz contract, test-only code).
    #[test]
    #[ignore = "needs LH_PARAKEET_MODEL_DIR + LH_PARAKEET_WAV_PATH (no model in CI)"]
    fn real_model_decodes_en_wav() {
        let model_dir = std::env::var("LH_PARAKEET_MODEL_DIR")
            .expect("LH_PARAKEET_MODEL_DIR set for the ignored real-model test");
        let wav_path = std::env::var("LH_PARAKEET_WAV_PATH")
            .expect("LH_PARAKEET_WAV_PATH set for the ignored real-model test");
        let (samples, rate) = read_wav_pcm16(Path::new(&wav_path));
        let samples = if rate == DICTATION_SAMPLE_RATE {
            samples
        } else {
            resample_linear(&samples, rate, DICTATION_SAMPLE_RATE)
        };
        let mut cache = None;
        let text =
            transcribe_pcm(Path::new(&model_dir), &samples, &mut cache).expect("real model decode");
        assert!(
            text.to_lowercase().contains("country can do for you"),
            "unexpected transcript: {text:?}"
        );
    }

    /// Minimal RIFF/WAVE reader for the ignored test: walks chunks to
    /// `fmt ` (rate/channels/bits) and `data` (s16le samples, first
    /// channel only).
    fn read_wav_pcm16(path: &Path) -> (Vec<i16>, u32) {
        let bytes = std::fs::read(path).expect("read wav");
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let mut rate = 0u32;
        let mut channels = 1usize;
        let mut pos = 12usize;
        let mut data: &[u8] = &[];
        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let body = &bytes[pos + 8..(pos + 8 + size).min(bytes.len())];
            match id {
                b"fmt " => {
                    rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
                    channels = u16::from_le_bytes(body[2..4].try_into().unwrap()) as usize;
                }
                b"data" => data = body,
                _ => {}
            }
            pos += 8 + size + (size % 2);
        }
        assert!(rate > 0 && channels >= 1, "wav fmt chunk missing");
        let mut samples = Vec::new();
        for frame in data.chunks_exact(2 * channels) {
            samples.push(i16::from_le_bytes([frame[0], frame[1]]));
        }
        (samples, rate)
    }

    fn resample_linear(samples: &[i16], from: u32, to: u32) -> Vec<i16> {
        if samples.is_empty() || from == to {
            return samples.to_vec();
        }
        let out_len = samples.len() * to as usize / from as usize;
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let pos = i as f64 * f64::from(from) / f64::from(to);
            let lo = pos.floor() as usize;
            let hi = (lo + 1).min(samples.len() - 1);
            let frac = pos - lo as f64;
            let v = f64::from(samples[lo]) * (1.0 - frac) + f64::from(samples[hi]) * frac;
            out.push(v.round() as i16);
        }
        out
    }
}

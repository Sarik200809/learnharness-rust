//! Process-level worker tests: spawn the real binary with a bogus
//! model dir and speak the framing over its pipes (spike §6 — no
//! model download, no network; sherpa C++ diagnostics land on the
//! child's stderr, which these tests inherit harmlessly).

use std::io::Write;
use std::process::{Child, Command, Stdio};

use lh_stt_worker::{encode_request_frame, read_frame, MODEL_LOAD_FAILED, STATUS_ERROR};

fn spawn_bogus_worker() -> Child {
    Command::new(env!("CARGO_BIN_EXE_lh-stt-worker"))
        .arg("/nonexistent-lh-model-dir")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn lh-stt-worker")
}

// Recognizer-create failure over the wire: error reply frame, no panic.
#[test]
fn spawned_worker_bogus_model_dir_replies_error_frame() {
    let mut child = spawn_bogus_worker();
    let mut stdin = child.stdin.take().expect("stdin piped");
    let loud = vec![12_000i16; 16_000];
    stdin
        .write_all(&encode_request_frame(9, &loud))
        .expect("write request");
    stdin.flush().expect("flush request");
    let mut stdout = child.stdout.take().expect("stdout piped");
    let payload = read_frame(&mut stdout).expect("read reply frame");
    let payload = payload.expect("worker replies before closing stdout");
    let id = u64::from_le_bytes(payload[0..8].try_into().unwrap());
    assert_eq!(id, 9);
    assert_eq!(payload[8], STATUS_ERROR);
    assert_eq!(&payload[9..], MODEL_LOAD_FAILED.as_bytes());
    drop(stdin);
    let status = child.wait().expect("worker exits on EOF");
    assert!(status.success(), "clean EOF exits 0, got {status}");
}

// EOF on stdin at a frame boundary → clean exit 0 (worker.cjs:77).
#[test]
fn spawned_worker_eof_exits_zero() {
    let mut child = spawn_bogus_worker();
    drop(child.stdin.take().expect("stdin piped"));
    let status = child.wait().expect("worker exits on EOF");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn spawned_worker_without_model_dir_arg_exits_2() {
    let status = Command::new(env!("CARGO_BIN_EXE_lh-stt-worker"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .expect("run without argv[1]");
    assert_eq!(status.code(), Some(2));
}

//! `lh-stt-worker` binary: argv[1] is the model dir for the child's
//! whole life (the supervisor respawns on change — spike §4.1). stdin
//! carries framed requests, stdout framed replies; EOF on stdin exits
//! 0 (TS `worker.cjs:77` disconnect → `process.exit(0)`).

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(model_dir) = lh_stt_worker::model_dir_arg(std::env::args()) else {
        // No model dir: nothing lawful to do. Exit non-zero so the
        // supervisor's spawn surfaces as its generic failure instead
        // of a hang (stderr is nulled by the supervisor, TS parity).
        return ExitCode::from(2);
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    let code = lh_stt_worker::run_worker(stdin.lock(), stdout.lock(), &model_dir);
    ExitCode::from(code as u8)
}

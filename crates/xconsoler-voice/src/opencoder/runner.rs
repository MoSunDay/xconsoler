//! Subprocess runner for `opencoder run` with live stdout/stderr streaming,
//! session-ID extraction, graceful `SIGINT` steer/cancel, and process-group cleanup.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::desktop_ctx;
use super::oc_env;
use super::parse::{
    build_argv, extract_progress_line, extract_session_id, new_ansi_stripper, pick_error_detail,
    strip_ansi, strip_ansi_chunk, take_valid_utf8, AnsiStripper,
};
use super::settings::OpencoderSettings;

const POLL_TICK: Duration = Duration::from_millis(40);
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
const SIGINT_GRACE: Duration = Duration::from_millis(2_000);
const TERM_GRACE: Duration = Duration::from_millis(150);
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERR_LINE_BYTES: usize = 16 * 1024;

/// Inputs for one `opencoder run` turn.
pub struct TurnRequest<'a> {
    pub settings: &'a OpencoderSettings,
    pub session_id: Option<&'a str>,
    pub prompt: &'a str,
    pub prompt_file: Option<&'a Path>,
}

/// Successful `opencoder run` completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnResult {
    pub session_id: Option<String>,
    pub output: String,
}

/// Why an in-flight `opencoder run` turn should stop early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    Exit,
    CancelTurn,
    Steer,
}

/// Failure / interruption outcomes for one `opencoder run` turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnError {
    Cancelled {
        session_id: Option<String>,
    },
    Steered {
        session_id: Option<String>,
    },
    TimedOut,
    SpawnFailed(String),
    NonZero {
        exit_code: i32,
        detail: String,
        session_id: Option<String>,
    },
}

enum PipeMsg {
    OutChunk(String),
    OutEof,
    ErrLine(String),
    ErrEof,
}

struct StreamState {
    output: String,
    ansi: AnsiStripper,
    err_lines: Vec<String>,
    session_id: Option<String>,
    out_eof: bool,
    err_eof: bool,
}

/// Executes one `opencoder run` turn, streaming output/progress via callbacks.
pub fn run_turn<FOut, FProg, FCancel>(
    req: &TurnRequest<'_>,
    mut on_output: FOut,
    mut on_progress: FProg,
    cancel_reason: FCancel,
) -> Result<TurnResult, TurnError>
where
    FOut: FnMut(&str),
    FProg: FnMut(&str),
    FCancel: Fn() -> Option<CancelReason>,
{
    let argv = build_argv(req);
    let mut child = spawn_opencoder(&argv, req.settings)
        .map_err(|err| TurnError::SpawnFailed(format!("opencoder spawn {}: {err}", argv[0])))?;
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let (pipe_tx, pipe_rx) = mpsc::channel::<PipeMsg>();
    let out_handle = spawn_stdout_reader(stdout, pipe_tx.clone());
    let err_handle = spawn_stderr_reader(stderr, pipe_tx);

    let deadline = Instant::now() + Duration::from_millis(req.settings.timeout_ms.max(5_000));
    let mut state = StreamState {
        output: String::new(),
        ansi: new_ansi_stripper(),
        err_lines: Vec::new(),
        session_id: None,
        out_eof: false,
        err_eof: false,
    };

    let mut exit_status: Option<std::process::ExitStatus> = None;
    let mut drain_until: Option<Instant> = None;
    let mut interrupt_kind: Option<CancelReason> = None;
    let mut interrupt_deadline: Option<Instant> = None;
    let mut hard_abort: Option<TurnError> = None;

    loop {
        while let Ok(msg) = pipe_rx.try_recv() {
            apply_pipe_msg(msg, &mut state, &mut on_output, &mut on_progress);
        }

        if exit_status.is_none() {
            if let Some(reason) = cancel_reason() {
                match reason {
                    CancelReason::Exit => {
                        kill_process_group(&mut child);
                        hard_abort = Some(TurnError::Cancelled {
                            session_id: state.session_id.clone(),
                        });
                        break;
                    }
                    CancelReason::CancelTurn | CancelReason::Steer => {
                        if interrupt_kind.is_none() {
                            interrupt_kind = Some(reason);
                            interrupt_deadline = Some(Instant::now() + SIGINT_GRACE);
                            send_sigint_to_child(&child);
                        } else if reason == CancelReason::CancelTurn {
                            interrupt_kind = Some(CancelReason::CancelTurn);
                        }
                    }
                }
            }
            if interrupt_deadline.is_some_and(|until| Instant::now() >= until) {
                kill_process_group(&mut child);
                let sid = state.session_id.clone();
                hard_abort = Some(match interrupt_kind {
                    Some(CancelReason::Steer) => TurnError::Steered { session_id: sid },
                    _ => TurnError::Cancelled { session_id: sid },
                });
                break;
            }
            if interrupt_kind.is_none() && Instant::now() >= deadline {
                kill_process_group(&mut child);
                hard_abort = Some(TurnError::TimedOut);
                break;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    drain_until = Some(Instant::now() + PIPE_DRAIN_GRACE);
                }
                Ok(None) => {}
                Err(err) => {
                    kill_process_group(&mut child);
                    hard_abort = Some(TurnError::SpawnFailed(format!("opencoder wait: {err}")));
                    break;
                }
            }
        } else if (state.out_eof && state.err_eof)
            || drain_until.is_some_and(|until| Instant::now() >= until)
        {
            break;
        }

        match pipe_rx.recv_timeout(POLL_TICK) {
            Ok(msg) => apply_pipe_msg(msg, &mut state, &mut on_output, &mut on_progress),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                state.out_eof = true;
                state.err_eof = true;
            }
        }
    }

    if let Some(err) = hard_abort {
        drop(pipe_rx);
        let grace_until = Instant::now() + Duration::from_millis(50);
        while (!out_handle.is_finished() || !err_handle.is_finished())
            && Instant::now() < grace_until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        if out_handle.is_finished() {
            let _ = out_handle.join();
        }
        if err_handle.is_finished() {
            let _ = err_handle.join();
        }
        return Err(err);
    }
    if state.out_eof {
        let _ = out_handle.join();
    }
    if state.err_eof {
        let _ = err_handle.join();
    }

    if let Some(kind) = interrupt_kind {
        return Err(match kind {
            CancelReason::Steer => TurnError::Steered {
                session_id: state.session_id,
            },
            CancelReason::CancelTurn | CancelReason::Exit => TurnError::Cancelled {
                session_id: state.session_id,
            },
        });
    }

    let status = exit_status.expect("loop exited only on abort or exit_status");
    let clean_out = state.output.trim().to_string();
    if status.success() {
        Ok(TurnResult {
            session_id: state.session_id,
            output: clean_out,
        })
    } else {
        let code = status.code().unwrap_or(-1);
        let detail = pick_error_detail(&state.err_lines, &clean_out, code);
        Err(TurnError::NonZero {
            exit_code: code,
            detail,
            session_id: state.session_id,
        })
    }
}

fn apply_pipe_msg<FOut: FnMut(&str), FProg: FnMut(&str)>(
    msg: PipeMsg,
    state: &mut StreamState,
    on_output: &mut FOut,
    on_progress: &mut FProg,
) {
    match msg {
        PipeMsg::OutChunk(chunk) => {
            let clean = strip_ansi_chunk(&mut state.ansi, &chunk);
            if state.output.len() < MAX_OUTPUT_BYTES {
                let room = MAX_OUTPUT_BYTES - state.output.len();
                if clean.len() <= room {
                    state.output.push_str(&clean);
                } else {
                    let mut cut = room;
                    while cut > 0 && !clean.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    state.output.push_str(&clean[..cut]);
                }
            }
            let trimmed = state.output.trim();
            if !trimmed.is_empty() {
                on_output(trimmed);
            }
        }
        PipeMsg::OutEof => state.out_eof = true,
        PipeMsg::ErrLine(raw) => {
            let clean = strip_ansi(&raw);
            if let Some(sid) = extract_session_id(&clean) {
                state.session_id = Some(sid);
            } else if let Some(prog) = extract_progress_line(&clean) {
                on_progress(&prog);
            }
            let trimmed = clean.trim();
            if !trimmed.is_empty() {
                state.err_lines.push(trimmed.to_string());
                if state.err_lines.len() > 40 {
                    state.err_lines.remove(0);
                }
            }
        }
        PipeMsg::ErrEof => state.err_eof = true,
    }
}

fn spawn_opencoder(argv: &[String], settings: &OpencoderSettings) -> std::io::Result<Child> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    desktop_ctx::ensure_desktop_env(&mut cmd);
    if settings.uses_dedicated_env {
        oc_env::apply_lan_no_proxy(&mut cmd, &settings.env_spec.base_url);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
}

fn spawn_stdout_reader(
    mut stdout: std::process::ChildStdout,
    tx: mpsc::Sender<PipeMsg>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("xc-oc-stdout".to_string())
        .spawn(move || {
            let mut buf = [0u8; 2048];
            let mut pending = Vec::new();
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        pending.extend_from_slice(&buf[..n]);
                        let text = take_valid_utf8(&mut pending);
                        if !text.is_empty() {
                            let _ = tx.send(PipeMsg::OutChunk(text));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if !pending.is_empty() {
                let tail = String::from_utf8_lossy(&pending).into_owned();
                let _ = tx.send(PipeMsg::OutChunk(tail));
            }
            let _ = tx.send(PipeMsg::OutEof);
        })
        .expect("spawn stdout reader")
}

fn spawn_stderr_reader(
    stderr: std::process::ChildStderr,
    tx: mpsc::Sender<PipeMsg>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("xc-oc-stderr".to_string())
        .spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut raw = Vec::with_capacity(256);
            loop {
                raw.clear();
                match (&mut reader)
                    .take(MAX_ERR_LINE_BYTES as u64)
                    .read_until(b'\n', &mut raw)
                {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&raw).into_owned();
                        if tx.send(PipeMsg::ErrLine(line)).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = tx.send(PipeMsg::ErrEof);
        })
        .expect("spawn stderr reader")
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: std::os::raw::c_int, sig: std::os::raw::c_int) -> std::os::raw::c_int;
}

#[cfg(unix)]
const SIGINT: std::os::raw::c_int = 2;
#[cfg(unix)]
const SIGKILL: std::os::raw::c_int = 9;
#[cfg(unix)]
const SIGTERM: std::os::raw::c_int = 15;

#[cfg(unix)]
fn send_pgid_signal(child: &Child, sig: std::os::raw::c_int) {
    let pid = child.id();
    if pid > 0 && pid <= i32::MAX as u32 {
        // SAFETY: valid negative process-group id created via `process_group(0)`
        // and standard POSIX signal number before reaping `child`.
        unsafe {
            let _ = kill(-(pid as std::os::raw::c_int), sig);
        }
    }
}

fn send_sigint_to_child(child: &Child) {
    #[cfg(unix)]
    send_pgid_signal(child, SIGINT);
    #[cfg(not(unix))]
    let _ = child;
}

fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        send_pgid_signal(child, SIGTERM);
        let until = Instant::now() + TERM_GRACE;
        let mut exited = false;
        while Instant::now() < until {
            if matches!(child.try_wait(), Ok(Some(_))) {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Only SIGKILL the process group while `child` has NOT been reaped;
        // once `try_wait()` reaps the leader, its PID/PGID may be recycled by the OS.
        if exited {
            return;
        }
        send_pgid_signal(child, SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

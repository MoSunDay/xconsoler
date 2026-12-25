//! Microphone capture without dependencies: spawn a recorder command with a
//! kill watchdog and stream s16le mono PCM from its stdout.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use super::capture_wav::{strip_wav_header, wav_bytes, BITS_PER_SAMPLE, CHANNELS};

const WATCHDOG_TICK: Duration = Duration::from_millis(100);

/// Candidate argv for `capture_command = "auto"`, in probe order.
pub fn auto_commands(sample_rate: u32) -> Vec<Vec<String>> {
    #[cfg(target_os = "macos")]
    {
        macos_auto_commands(sample_rate)
    }
    #[cfg(not(target_os = "macos"))]
    {
        linux_auto_commands(sample_rate)
    }
}

/// Linux candidate recorders (PipeWire / PulseAudio / ALSA).
pub fn linux_auto_commands(sample_rate: u32) -> Vec<Vec<String>> {
    let rate = sample_rate.to_string();
    vec![
        vec![
            "pw-record".into(),
            "--format=s16".into(),
            "--rate".into(),
            rate.clone(),
            "--channels=1".into(),
            "-".into(),
        ],
        vec![
            "parec".into(),
            "--raw".into(),
            "--format=s16le".into(),
            "--rate".into(),
            rate.clone(),
            "--channels=1".into(),
        ],
        vec![
            "arecord".into(),
            "-q".into(),
            "-t".into(),
            "raw".into(),
            "-f".into(),
            "S16_LE".into(),
            "-r".into(),
            rate,
            "-c".into(),
            "1".into(),
        ],
    ]
}

/// macOS CLI fallback recorders (SoX `rec` / FFmpeg AVFoundation).
pub fn macos_auto_commands(sample_rate: u32) -> Vec<Vec<String>> {
    let rate = sample_rate.to_string();
    vec![
        vec![
            "rec".into(),
            "-q".into(),
            "-t".into(),
            "raw".into(),
            "-e".into(),
            "signed-integer".into(),
            "-b".into(),
            "16".into(),
            "-c".into(),
            "1".into(),
            "-r".into(),
            rate.clone(),
            "-".into(),
        ],
        vec![
            "ffmpeg".into(),
            "-nostdin".into(),
            "-loglevel".into(),
            "error".into(),
            "-f".into(),
            "avfoundation".into(),
            "-i".into(),
            ":default".into(),
            "-ac".into(),
            "1".into(),
            "-ar".into(),
            rate,
            "-f".into(),
            "s16le".into(),
            "pipe:1".into(),
        ],
    ]
}

/// Resolves `capture_command`, optionally binding PipeWire/PulseAudio AEC source.
pub fn resolve_capture_command_with_target(
    command: &str,
    sample_rate: u32,
    target_source: Option<&str>,
) -> Option<Vec<String>> {
    let trimmed = command.trim();
    if trimmed == "auto" {
        let mut argv = auto_commands(sample_rate)
            .into_iter()
            .find(|argv| find_in_path(&argv[0]).is_some())?;
        if let Some(src) = target_source.filter(|s| !s.trim().is_empty()) {
            if argv[0] == "pw-record" {
                argv.insert(1, "--latency=20ms".into());
                argv.insert(2, "--target".into());
                argv.insert(3, src.to_string());
            } else if argv[0] == "parec" {
                argv.insert(1, format!("--device={src}"));
            }
        }
        return Some(argv);
    }
    let argv: Vec<String> = trimmed.split_whitespace().map(String::from).collect();
    (!argv.is_empty()).then_some(argv)
}

/// First directory on `PATH` (or `extra_dirs`) containing an executable `name`.
pub fn find_in_path_or(name: &str, extra_dirs: &[&str]) -> Option<PathBuf> {
    if let Some(found) = find_in_path(name) {
        return Some(found);
    }
    if name.contains('/') {
        return None;
    }
    extra_dirs
        .iter()
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|path| is_executable(path))
}

/// First directory on `PATH` containing an executable `name`.
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return is_executable(Path::new(name)).then(|| PathBuf::from(name));
    }
    std::env::var_os("PATH")?
        .to_string_lossy()
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|path| is_executable(path))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    !meta.is_dir() && is_executable_mode(&meta)
}

#[cfg(unix)]
fn is_executable_mode(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable_mode(_meta: &fs::Metadata) -> bool {
    false
}

/// Running capture process with optional kill watchdog and guaranteed Drop reap.
pub struct Recorder {
    pub child: Arc<Mutex<Child>>,
    pub stdout: ChildStdout,
    watchdog: Option<Watchdog>,
    reaped: bool,
}

struct Watchdog {
    disarm: Sender<()>,
    armed: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Spawns `argv` with stdout piped and a kill watchdog for silent/wedged recorders.
pub fn start_guarded(
    argv: &[String],
    deadline: Instant,
    should_kill: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<Recorder> {
    let (child, stdout) = spawn(argv)?;
    let (tx, rx) = mpsc::channel::<()>();
    let watched = Arc::clone(&child);
    let armed = Arc::new(AtomicBool::new(true));
    let still_armed = Arc::clone(&armed);
    let spawn_watchdog = std::thread::Builder::new()
        .name("xc-recorder-watchdog".to_string())
        .spawn(move || loop {
            match rx.recv_timeout(WATCHDOG_TICK) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if !still_armed.load(Ordering::Acquire) {
                return;
            }
            if should_kill() || Instant::now() >= deadline {
                kill_child(&watched);
                return;
            }
        });
    if spawn_watchdog.is_err() {
        kill_child(&child);
        let _ = child.lock().unwrap_or_else(|p| p.into_inner()).wait();
        return Err(io::Error::other("recorder watchdog spawn failed"));
    }
    Ok(Recorder {
        child,
        stdout,
        watchdog: Some(Watchdog {
            disarm: tx,
            armed,
            handle: Some(spawn_watchdog.expect("checked above")),
        }),
        reaped: false,
    })
}

fn kill_child(child: &Arc<Mutex<Child>>) {
    let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
    kill_process_tree(&mut guard);
}

fn kill_process_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        let pgid = format!("-{}", child.id());
        #[cfg(target_os = "macos")]
        let args = ["-KILL", pgid.as_str()];
        #[cfg(not(target_os = "macos"))]
        let args = ["-KILL", "--", pgid.as_str()];
        let _ = Command::new("kill")
            .args(args)
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

fn spawn(argv: &[String]) -> io::Result<(Arc<Mutex<Child>>, ChildStdout)> {
    #[cfg(unix)]
    let mut command = {
        use std::os::unix::process::CommandExt;
        let mut command = command_for(argv);
        command.process_group(0);
        command
    };
    #[cfg(not(unix))]
    let mut command = command_for(argv);
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("stdout was piped");
    Ok((Arc::new(Mutex::new(child)), stdout))
}

fn command_for(argv: &[String]) -> Command {
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    command
}

/// Disarms watchdog, kills the recorder process group, and reaps the child once.
pub fn stop(recorder: &mut Recorder) {
    if let Some(watchdog) = recorder.watchdog.take() {
        watchdog.armed.store(false, Ordering::Release);
        drop(watchdog.disarm);
        if let Some(handle) = watchdog.handle {
            let _ = handle.join();
        }
    }
    if recorder.reaped {
        return;
    }
    recorder.reaped = true;
    let mut guard = recorder.child.lock().unwrap_or_else(|p| p.into_inner());
    kill_process_tree(&mut guard);
    let _ = guard.wait();
}

impl Drop for Recorder {
    fn drop(&mut self) {
        stop(self);
    }
}

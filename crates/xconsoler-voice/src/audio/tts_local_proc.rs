//! Process-group runner, private `0600` temp WAV guard, and model directory
//! probes shared by `tts_local`.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const POLL_TICK: Duration = Duration::from_millis(25);
const MAX_TTS_STDOUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_TTS_STDERR_BYTES: usize = 256 * 1024;

/// Private `0600` temp WAV file cleaned automatically on `Drop`.
pub(super) struct TempAudioFile {
    pub(super) path: PathBuf,
}

impl Drop for TempAudioFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) fn alloc_temp_wav(tag: &str) -> Result<TempAudioFile, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let dir = std::env::temp_dir();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("xconsoler-tts-{tag}-{pid}-{seq}.wav"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(_) => return Ok(TempAudioFile { path }),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("tts temp wav create: {err}")),
        }
    }
    Err("tts temp wav create: could not allocate unique file".to_string())
}

pub(super) fn run_cli_capture_stdout(
    argv: &[String],
    stdin_bytes: Option<&[u8]>,
    timeout_ms: u64,
    should_stop: &dyn Fn() -> bool,
) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("tts spawn {}: {err}", argv[0]))?;
    // Spawn stdout & stderr drainers BEFORE writing stdin so child processes
    // that emit audio or logs while reading stdin never deadlock the OS pipe.
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let (out_tx, out_rx) = mpsc::channel();
    let out_handle = std::thread::spawn(move || {
        let mut r = stdout;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        loop {
            match r.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    let room = MAX_TTS_STDOUT_BYTES.saturating_sub(buf.len());
                    if room > 0 {
                        buf.extend_from_slice(&tmp[..n.min(room)]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = out_tx.send(buf);
    });
    let err_handle = std::thread::spawn(move || {
        let mut r = stderr;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            match r.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    let room = MAX_TTS_STDERR_BYTES.saturating_sub(buf.len());
                    if room > 0 {
                        buf.extend_from_slice(&tmp[..n.min(room)]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buf).trim().to_string()
    });
    let stdin_handle = if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        let owned = bytes.to_vec();
        Some(std::thread::spawn(move || {
            let _ = stdin.write_all(&owned);
        }))
    } else {
        None
    };

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1_000));
    let status = loop {
        if should_stop() {
            kill_group(&mut child);
            if let Some(h) = stdin_handle {
                let _ = h.join();
            }
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err("cancelled".to_string());
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
            if let Some(h) = stdin_handle {
                let _ = h.join();
            }
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err(format!("tts {}: timed out after {timeout_ms} ms", argv[0]));
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(POLL_TICK),
            Err(err) => {
                kill_group(&mut child);
                if let Some(h) = stdin_handle {
                    let _ = h.join();
                }
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(format!("tts wait {}: {err}", argv[0]));
            }
        }
    };
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    let _ = out_handle.join();
    let stderr_msg = err_handle.join().unwrap_or_default();
    let stdout_bytes = out_rx.recv().unwrap_or_default();
    if !status.success() {
        let detail = if stderr_msg.is_empty() {
            format!("exit {:?}", status.code())
        } else {
            stderr_msg
        };
        return Err(format!("tts {} failed: {detail}", argv[0]));
    }
    Ok(stdout_bytes)
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: std::os::raw::c_int, sig: std::os::raw::c_int) -> std::os::raw::c_int;
}

fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if pid > 0 && pid <= i32::MAX as u32 {
            // SAFETY: valid negative process-group id created via `process_group(0)`
            // and standard POSIX `SIGKILL` (9) before reaping `child`.
            unsafe {
                let _ = kill(-(pid as std::os::raw::c_int), 9);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(super) fn resolve_sherpa_dir(spec: &str) -> Option<PathBuf> {
    let trimmed = spec.trim();
    if trimmed != "auto" && !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        return p.is_dir().then_some(p);
    }
    for root in default_models_roots() {
        let cand = root.join("sherpa-tts");
        if cand.is_dir() {
            return Some(cand);
        }
    }
    None
}

pub(super) fn resolve_piper_model(spec: &str) -> Option<PathBuf> {
    let trimmed = spec.trim();
    if trimmed != "auto" && !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        return p.is_file().then_some(p);
    }
    for root in default_models_roots() {
        let dir = root.join("piper");
        if let Some(m) = find_first_with_ext(&dir, "onnx") {
            return Some(m);
        }
    }
    None
}

pub(super) fn find_first_with_ext(dir: &Path, ext: &str) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some(ext))
        .collect();
    entries.sort();
    entries.into_iter().next()
}

fn default_models_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for env_key in ["XCONSOLER_MODELS_DIR", "IOR_MODELS_DIR"] {
        if let Ok(custom) = std::env::var(env_key) {
            if !custom.trim().is_empty() {
                roots.push(PathBuf::from(custom));
            }
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            roots.push(PathBuf::from(&xdg).join("xconsoler/models"));
            roots.push(PathBuf::from(&xdg).join("ior/models"));
        }
    }
    if let Some(h) = std::env::var_os("HOME") {
        let home = PathBuf::from(h);
        roots.push(home.join(".local/share/xconsoler/models"));
        roots.push(home.join(".local/share/ior/models"));
    }
    roots
}

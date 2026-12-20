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
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "xconsoler-tts-{tag}-{}-{seq}.wav",
        std::process::id()
    ));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(&path)
        .map_err(|err| format!("tts temp wav create: {err}"))?;
    Ok(TempAudioFile { path })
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
    if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        let _ = stdin.write_all(bytes);
    }
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let (out_tx, out_rx) = mpsc::channel();
    let out_handle = std::thread::spawn(move || {
        let mut r = stdout;
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        let _ = out_tx.send(buf);
    });
    let err_handle = std::thread::spawn(move || {
        let mut r = stderr;
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1_000));
    let status = loop {
        if should_stop() {
            kill_group(&mut child);
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err("cancelled".to_string());
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
            let _ = out_handle.join();
            let _ = err_handle.join();
            return Err(format!("tts {}: timed out after {timeout_ms} ms", argv[0]));
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(POLL_TICK),
            Err(err) => {
                kill_group(&mut child);
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(format!("tts wait {}: {err}", argv[0]));
            }
        }
    };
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

fn kill_group(child: &mut Child) {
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

//! Local SenseVoice-Small ASR through the `sherpa-onnx-offline` CLI.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::capture;
use super::sherpa_hotwords::{
    self, HotwordSupport, SherpaHotwordEntry, DEFAULT_HOTWORDS_SCORE, DEFAULT_LOCAL_HOTWORDS_MAX,
};
use super::temp_wav;
use crate::net::json;

/// The int8 model file expected directly inside the model directory.
pub const MODEL_FILE: &str = "model.int8.onnx";
/// The token table expected next to the model.
pub const TOKENS_FILE: &str = "tokens.txt";
/// Default `voice.asr.sensevoice_command`.
pub const DEFAULT_COMMAND: &str = "auto";
/// Default `voice.asr.sensevoice_model_dir`.
pub const DEFAULT_MODEL_DIR: &str = "auto";
/// Default `voice.asr.sensevoice_threads`.
pub const DEFAULT_THREADS: u32 = 2;
/// Default `voice.asr.timeout_ms`.
pub const DEFAULT_TIMEOUT_MS: u64 = 20_000;

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_SV_STDOUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_SV_STDERR_BYTES: usize = 256 * 1024;

/// Raw `[voice.asr]` knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenseVoiceConfig {
    pub command: String,
    pub model_dir: String,
    pub num_threads: u32,
    pub timeout_ms: u64,
}

impl Default for SenseVoiceConfig {
    fn default() -> Self {
        SenseVoiceConfig {
            command: DEFAULT_COMMAND.to_string(),
            model_dir: DEFAULT_MODEL_DIR.to_string(),
            num_threads: DEFAULT_THREADS,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

/// Probe-resolved local engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenseVoiceSettings {
    pub argv: Vec<String>,
    pub model_dir: PathBuf,
    pub num_threads: u32,
    pub timeout_ms: u64,
    pub hotwords_support: HotwordSupport,
}

/// Resolves raw knobs into a runnable engine, or `None` if unavailable.
pub fn resolve(config: &SenseVoiceConfig) -> Option<SenseVoiceSettings> {
    let model_dir = probe_model_dir(&config.model_dir)?;
    let argv = resolve_command(&config.command)?;
    let hotwords_support = sherpa_hotwords::detect_model_support(&model_dir);
    Some(SenseVoiceSettings {
        argv,
        model_dir,
        num_threads: config.num_threads,
        timeout_ms: config.timeout_ms,
        hotwords_support,
    })
}

/// Resolves `sensevoice_model_dir`.
pub fn probe_model_dir(explicit: &str) -> Option<PathBuf> {
    let trimmed = explicit.trim();
    if trimmed == "auto" {
        return auto_model_dirs()
            .into_iter()
            .find(|dir| has_model_files(dir));
    }
    let dir = PathBuf::from(trimmed);
    has_model_files(&dir).then_some(dir)
}

fn auto_model_dirs() -> Vec<PathBuf> {
    auto_model_dirs_from(
        std::env::var_os("XCONSOLER_MODELS_DIR")
            .or_else(|| std::env::var_os("IOR_MODELS_DIR"))
            .map(PathBuf::from),
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
        std::env::var_os("IOR_BUNDLE_DATA_DIR").map(PathBuf::from),
        cfg!(target_os = "macos"),
    )
}

fn auto_model_dirs_from(
    models_root: Option<PathBuf>,
    data_home: Option<PathBuf>,
    home: Option<PathBuf>,
    bundle_dir: Option<PathBuf>,
    is_macos: bool,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if let Some(root) = models_root {
        if !root.as_os_str().is_empty() {
            push_unique(root.join("sensevoice-small"));
        }
    }
    if is_macos {
        if let Some(ref home) = home {
            if !home.as_os_str().is_empty() {
                push_unique(
                    home.join("Library")
                        .join("Application Support")
                        .join("xconsoler")
                        .join("models")
                        .join("sensevoice-small"),
                );
                push_unique(
                    home.join("Library")
                        .join("Application Support")
                        .join("ior")
                        .join("models")
                        .join("sensevoice-small"),
                );
            }
        }
    }
    if let Some(data_home) = data_home {
        if !data_home.as_os_str().is_empty() {
            push_unique(data_home.join("xconsoler/models/sensevoice-small"));
            push_unique(data_home.join("ior/models/sensevoice-small"));
        }
    }
    if let Some(home) = home {
        if !home.as_os_str().is_empty() {
            push_unique(home.join(".local/share/xconsoler/models/sensevoice-small"));
            push_unique(home.join(".local/share/ior/models/sensevoice-small"));
        }
    }
    if let Some(bundle) = bundle_dir {
        if !bundle.as_os_str().is_empty() {
            push_unique(bundle.join("models/sensevoice-small"));
        }
    }
    dirs
}

fn has_model_files(dir: &Path) -> bool {
    dir.join(MODEL_FILE).is_file() && dir.join(TOKENS_FILE).is_file()
}

/// Resolves `sensevoice_command`.
pub fn resolve_command(command: &str) -> Option<Vec<String>> {
    let trimmed = command.trim();
    if trimmed == "auto" {
        let extra: &[&str] = if cfg!(target_os = "macos") {
            &["/opt/homebrew/bin", "/usr/local/bin"]
        } else {
            &[]
        };
        return capture::find_in_path_or("sherpa-onnx-offline", extra)
            .map(|path| vec![path.to_string_lossy().into_owned()]);
    }
    let argv: Vec<String> = trimmed.split_whitespace().map(String::from).collect();
    (!argv.is_empty()).then_some(argv)
}

/// Builds the exact CLI argv without hotword flags.
pub fn build_argv(settings: &SenseVoiceSettings, wav_path: &Path) -> Vec<String> {
    build_argv_with_hotwords(settings, wav_path, None, DEFAULT_HOTWORDS_SCORE)
}

/// Builds CLI argv, inserting hotwords flags only when supported.
pub fn build_argv_with_hotwords(
    settings: &SenseVoiceSettings,
    wav_path: &Path,
    hotwords_file: Option<&Path>,
    default_score: f32,
) -> Vec<String> {
    let mut argv = settings.argv.clone();
    argv.push(format!(
        "--sense-voice-model={}",
        settings.model_dir.join(MODEL_FILE).display()
    ));
    argv.push(format!(
        "--tokens={}",
        settings.model_dir.join(TOKENS_FILE).display()
    ));
    argv.push(format!("--num-threads={}", settings.num_threads));
    if let Some(hw_path) = hotwords_file {
        sherpa_hotwords::append_hotwords_argv(
            &mut argv,
            &settings.hotwords_support,
            hw_path,
            default_score,
        );
    }
    argv.push(wav_path.to_string_lossy().into_owned());
    argv
}

/// Runs one local transcription without hotwords.
pub fn transcribe(settings: &SenseVoiceSettings, wav: &[u8]) -> Result<String, String> {
    transcribe_with_hotwords(settings, wav, &[])
}

/// Runs one local transcription with optional personal-lexicon hotwords.
pub fn transcribe_with_hotwords(
    settings: &SenseVoiceSettings,
    wav: &[u8],
    hotwords: &[SherpaHotwordEntry],
) -> Result<String, String> {
    transcribe_with_hotwords_and_cancel(settings, wav, hotwords, &|| false)
}

/// Runs one local transcription with optional hotwords and ≤20 ms cancel polling.
pub fn transcribe_with_hotwords_and_cancel(
    settings: &SenseVoiceSettings,
    wav: &[u8],
    hotwords: &[SherpaHotwordEntry],
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    if cancelled() {
        return Err("cancelled".to_string());
    }
    let wav_path = temp_wav::write(wav).map_err(|err| format!("sensevoice temp wav: {err}"))?;
    let hw_path = if settings.hotwords_support.is_supported() && !hotwords.is_empty() {
        let formatted = sherpa_hotwords::format_hotwords_file(hotwords, DEFAULT_LOCAL_HOTWORDS_MAX);
        if formatted.is_empty() {
            None
        } else {
            match sherpa_hotwords::write_private_hotwords_file(&formatted) {
                Ok(p) => Some(p),
                Err(err) => {
                    let _ = fs::remove_file(&wav_path);
                    return Err(format!("sensevoice temp hotwords: {err}"));
                }
            }
        }
    } else {
        None
    };
    let result = run_offline(settings, &wav_path, hw_path.as_deref(), cancelled);
    let _ = fs::remove_file(&wav_path);
    if let Some(path) = hw_path {
        let _ = fs::remove_file(&path);
    }
    result
}

fn run_offline(
    settings: &SenseVoiceSettings,
    wav_path: &Path,
    hotwords_file: Option<&Path>,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    let argv = build_argv_with_hotwords(settings, wav_path, hotwords_file, DEFAULT_HOTWORDS_SCORE);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("sensevoice spawn {}: {err}", argv[0]))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "sensevoice missing stdout pipe".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "sensevoice missing stderr pipe".to_string())?;
    let stdout_reader = read_on_thread(stdout, MAX_SV_STDOUT_BYTES);
    let stderr_reader = read_on_thread(stderr, MAX_SV_STDERR_BYTES);

    let deadline = Instant::now() + Duration::from_millis(settings.timeout_ms.max(1));
    let mut outcome: Result<ExitStatus, String> = Err(format!(
        "sensevoice timed out after {}ms",
        settings.timeout_ms
    ));
    loop {
        if cancelled() {
            kill_group(&mut child);
            outcome = Err("cancelled".to_string());
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                outcome = Ok(status);
                break;
            }
            Ok(None) if Instant::now() >= deadline => {
                kill_group(&mut child);
                break;
            }
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(err) => {
                kill_group(&mut child);
                outcome = Err(format!("sensevoice wait: {err}"));
                break;
            }
        }
    }
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    let status = outcome?;
    if !status.success() {
        return Err(format!(
            "sensevoice exit {}: {}",
            status_code(&status),
            journal_tail(&stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&stdout);
    parse_transcript(&stdout).ok_or_else(|| {
        format!(
            "sensevoice produced no transcript ({})",
            journal_tail(&stderr)
        )
    })
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: std::os::raw::c_int, sig: std::os::raw::c_int) -> std::os::raw::c_int;
}

fn kill_group(child: &mut std::process::Child) {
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

fn read_on_thread(
    mut stream: impl Read + Send + 'static,
    max_bytes: usize,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let room = max_bytes.saturating_sub(out.len());
                    if room > 0 {
                        out.extend_from_slice(&buf[..n.min(room)]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        out
    })
}

fn status_code(status: &ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "signal".to_string(), |code| code.to_string())
}

fn journal_tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut tail: String = line.chars().take(300).collect();
    if line.chars().count() > 300 {
        tail.push_str("...");
    }
    if tail.is_empty() {
        "no stderr".to_string()
    } else {
        tail
    }
}

/// Extracts the transcript from the CLI's last non-empty line.
pub fn parse_transcript(stdout: &str) -> Option<String> {
    let line = stdout.lines().rev().find(|line| !line.trim().is_empty())?;
    let line = line.trim();
    if line.starts_with('{') {
        let text = json::extract_string_field(line, "text")?;
        let text = text.trim();
        return (!text.is_empty()).then(|| text.to_string());
    }
    for prefix in ["Text:", "text:", "TEXT:"] {
        if let Some(rest) = line.strip_prefix(prefix) {
            let rest = rest.trim();
            return (!rest.is_empty()).then(|| rest.to_string());
        }
    }
    (!line.is_empty()).then(|| line.to_string())
}

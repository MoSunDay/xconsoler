//! Linux PipeWire WebRTC acoustic echo cancellation (`module-echo-cancel`)
//! scoped session manager with clean fallback to pure-Rust software NLMS AEC.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use super::capture;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AecPreference {
    #[default]
    Auto,
    Pipewire,
    Software,
    Off,
}

impl AecPreference {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "auto" => Some(AecPreference::Auto),
            "pipewire" => Some(AecPreference::Pipewire),
            "software" => Some(AecPreference::Software),
            "off" => Some(AecPreference::Off),
            _ => None,
        }
    }
}

/// Active AEC audio-routing session; unloads its PipeWire module on `Drop`.
#[derive(Debug)]
pub struct AecAudioSession {
    pub mode_label: String,
    pub capture_target: Option<String>,
    pub playback_target: Option<String>,
    pub hardware_aec: bool,
    module_id: Option<String>,
    unload_cmd: Option<String>,
}

impl AecAudioSession {
    pub fn software_only(enabled: bool) -> Self {
        AecAudioSession {
            mode_label: if enabled {
                "software-nlms".to_string()
            } else {
                "off".to_string()
            },
            capture_target: None,
            playback_target: None,
            hardware_aec: false,
            module_id: None,
            unload_cmd: None,
        }
    }
}

impl Drop for AecAudioSession {
    fn drop(&mut self) {
        if let (Some(cmd), Some(id)) = (self.unload_cmd.take(), self.module_id.take()) {
            let _ = Command::new(cmd)
                .args(["unload-module", &id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Starts an AEC routing session for `pref` and `sample_rate`.
pub fn start_aec_session(pref: AecPreference, sample_rate: u32) -> AecAudioSession {
    match pref {
        AecPreference::Off => AecAudioSession::software_only(false),
        AecPreference::Software => AecAudioSession::software_only(true),
        AecPreference::Auto | AecPreference::Pipewire => {
            start_pipewire_with_runner("pactl", sample_rate, run_pactl)
        }
    }
}

pub fn build_load_module_args(source_name: &str, sink_name: &str, sample_rate: u32) -> Vec<String> {
    vec![
        "load-module".to_string(),
        "module-echo-cancel".to_string(),
        "aec_method=webrtc".to_string(),
        format!("source_name={source_name}"),
        format!("sink_name={sink_name}"),
        format!("rate={}", sample_rate.max(8_000)),
        "channels=1".to_string(),
    ]
}

fn start_pipewire_with_runner<F>(pactl_bin: &str, sample_rate: u32, runner: F) -> AecAudioSession
where
    F: Fn(&str, &[String]) -> Result<String, String>,
{
    if capture::find_in_path(pactl_bin).is_none() {
        return AecAudioSession::software_only(true);
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let src = format!("xc_aec_src_{pid}_{seq}");
    let sink = format!("xc_aec_sink_{pid}_{seq}");
    let args = build_load_module_args(&src, &sink, sample_rate);
    match runner(pactl_bin, &args) {
        Ok(out) => {
            let trimmed = out.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                AecAudioSession {
                    mode_label: "pipewire-webrtc".to_string(),
                    capture_target: Some(src),
                    playback_target: Some(sink),
                    hardware_aec: true,
                    module_id: Some(trimmed.to_string()),
                    unload_cmd: Some(pactl_bin.to_string()),
                }
            } else {
                AecAudioSession::software_only(true)
            }
        }
        Err(_) => AecAudioSession::software_only(true),
    }
}

fn run_pactl(bin: &str, args: &[String]) -> Result<String, String> {
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("pactl spawn: {err}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_runner_builds_pipewire_session_and_falls_back_cleanly() {
        let mut session =
            start_pipewire_with_runner("true", 16_000, |_, _| Ok("536870913\n".to_string()));
        assert_eq!(session.mode_label, "pipewire-webrtc");
        assert!(session.hardware_aec);
        session.unload_cmd = None;

        let degraded =
            start_pipewire_with_runner("true", 16_000, |_, _| Err("unavailable".to_string()));
        assert_eq!(degraded.mode_label, "software-nlms");
        assert!(!degraded.hardware_aec);
    }
}

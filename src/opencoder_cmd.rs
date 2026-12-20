//! Standalone `xconsoler` CLI routing for OpenCoder voice mode (`Ctrl+K`).

use xconsoler_voice::ipc::{self, VoiceIpcCommand};

use crate::cli::{Cli, OpencoderAction, ThemeChoice};

/// Dispatches `--opencoder-{toggle,stop,cancel,flush,status}` and exits.
pub fn run_opencoder_action(cli: &Cli, action: OpencoderAction) -> ! {
    let sock = ipc::voice_socket_path();
    match action {
        OpencoderAction::Status => {
            match ipc::send_command(&sock, VoiceIpcCommand::Status) {
                Ok(Some(json)) if !json.is_empty() => println!("{json}"),
                Ok(_) => println!("{{\"active\":false,\"phase\":\"idle\",\"phase_code\":0}}"),
                Err(e) => {
                    eprintln!("xconsoler: opencoder status failed: {e}");
                    std::process::exit(1);
                }
            }
            std::process::exit(0);
        }
        OpencoderAction::Stop => send_control_and_exit(&sock, VoiceIpcCommand::Stop),
        OpencoderAction::Cancel => send_control_and_exit(&sock, VoiceIpcCommand::Cancel),
        OpencoderAction::Flush => send_control_and_exit(&sock, VoiceIpcCommand::Flush),
        OpencoderAction::Toggle => {
            match ipc::send_command(&sock, VoiceIpcCommand::Toggle) {
                Ok(Some(_)) => std::process::exit(0),
                Ok(None) => launch_voice_overlay(cli),
                Err(e) => {
                    eprintln!("xconsoler: opencoder toggle IPC warning: {e}");
                    launch_voice_overlay(cli)
                }
            }
        }
    }
}

fn send_control_and_exit(sock: &std::path::Path, cmd: VoiceIpcCommand) -> ! {
    if let Err(e) = ipc::send_command(sock, cmd) {
        eprintln!("xconsoler: opencoder {} failed: {e}", cmd.wire_str());
        std::process::exit(1);
    }
    std::process::exit(0);
}

#[cfg(all(target_os = "linux", feature = "wayland"))]
fn launch_voice_overlay(cli: &Cli) -> ! {
    use xconsoler_cui::voice::VoiceThemeMode;
    use xconsoler_wayland::{default_voice_overlay_config, run_voice_overlay};

    let mut cfg = default_voice_overlay_config();
    cfg.theme = match cli.theme {
        ThemeChoice::GlassLight => VoiceThemeMode::Light,
        ThemeChoice::Kanagawa | ThemeChoice::GlassDark => VoiceThemeMode::Dark,
    };
    cfg.blur = matches!(cli.theme, ThemeChoice::GlassDark | ThemeChoice::GlassLight);
    if cli.app_id != "xconsoler" {
        cfg.app_id = cli.app_id.clone();
    }
    cfg.opencoder_config_path = cli.opencoder_config.clone();

    match run_voice_overlay(cfg) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("xconsoler: opencoder voice overlay failed: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(all(not(target_os = "linux"), feature = "desktop"))]
fn launch_voice_overlay(cli: &Cli) -> ! {
    use xconsoler_cui::voice::VoiceThemeMode;
    use xconsoler_desktop::{default_voice_desktop_config, run_voice_desktop};

    let mut cfg = default_voice_desktop_config();
    cfg.theme = match cli.theme {
        ThemeChoice::GlassLight => VoiceThemeMode::Light,
        ThemeChoice::Kanagawa | ThemeChoice::GlassDark => VoiceThemeMode::Dark,
    };
    cfg.opencoder_config_path = cli.opencoder_config.clone();

    match run_voice_desktop(cfg) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("xconsoler: opencoder voice overlay failed: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(any(
    all(target_os = "linux", feature = "wayland"),
    all(not(target_os = "linux"), feature = "desktop")
)))]
fn launch_voice_overlay(_cli: &Cli) -> ! {
    eprintln!("xconsoler: built without GUI voice overlay support");
    std::process::exit(2);
}

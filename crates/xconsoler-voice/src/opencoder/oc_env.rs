//! Dedicated OpenCoder Env (`ior-desktop-ui`) provisioning and LAN `NO_PROXY` bypass.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::oc_env_doc::{IOR_DESKTOP_CLI_DOC, WORKSPACE_AGENTS_MD};

pub const DEDICATED_ENV_NAME: &str = "ior-desktop-ui";
pub const DEFAULT_ENV_PROVIDER: &str = "node03-qwen4";
pub const DEFAULT_ENV_BASE_URL: &str = "http://node03:9001/v1";
pub const DEFAULT_ENV_MODEL: &str = "Qwen4-35B-A3B-FP8";
pub const DEFAULT_ENV_CONTEXT_LIMIT: u32 = 312_000;

const CLI_ENTRY_NAME: &str = "ior-desktop";

/// Plain-data specification for provisioning the dedicated OpenCoder Env.
#[derive(Clone, PartialEq, Eq)]
pub struct DedicatedEnvSpec {
    pub env_name: String,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub context_limit: u32,
}

impl fmt::Debug for DedicatedEnvSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key_state = if self.api_key.trim().is_empty() {
            "<unset>"
        } else {
            "<set>"
        };
        f.debug_struct("DedicatedEnvSpec")
            .field("env_name", &self.env_name)
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &key_state)
            .field("api_key_env", &self.api_key_env)
            .field("context_limit", &self.context_limit)
            .finish()
    }
}

pub fn default_env_spec() -> DedicatedEnvSpec {
    DedicatedEnvSpec {
        env_name: DEDICATED_ENV_NAME.to_string(),
        provider: DEFAULT_ENV_PROVIDER.to_string(),
        base_url: DEFAULT_ENV_BASE_URL.to_string(),
        model: DEFAULT_ENV_MODEL.to_string(),
        api_key: String::new(),
        api_key_env: String::new(),
        context_limit: DEFAULT_ENV_CONTEXT_LIMIT,
    }
}

/// Dedicated voice-UI workspace directory used when `[opencoder].workdir` is empty.
/// Reuses existing `~/.local/share/fcitx5/ior/opencoder-ui` if present for seamless
/// migration; otherwise creates `~/.local/share/xconsoler/opencoder-ui`.
pub fn default_ui_workspace_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let legacy = PathBuf::from(&home)
                .join("Library")
                .join("Application Support")
                .join("ior")
                .join("opencoder-ui");
            if legacy.is_dir() {
                return legacy;
            }
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("xconsoler")
                .join("opencoder-ui");
        }
        PathBuf::from(".")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let data_base = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local").join("share"))
            });
        let Some(base) = data_base else {
            return PathBuf::from(".");
        };
        let legacy = base.join("fcitx5").join("ior").join("opencoder-ui");
        if legacy.is_dir() {
            return legacy;
        }
        base.join("xconsoler").join("opencoder-ui")
    }
}

pub fn opencoder_envs_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".opencoder").join("envs"))
}

pub fn render_cli_json() -> String {
    let escaped = json_escape(IOR_DESKTOP_CLI_DOC);
    format!(
        "{{\n  \"{CLI_ENTRY_NAME}\": {{\n    \"enabled\": true,\n    \"inject_to\": [\"all\"],\n    \"content\": \"{escaped}\"\n  }}\n}}\n"
    )
}

pub fn render_skills_json() -> &'static str {
    "{\n  \"chrome-headless\": {\n    \"enabled\": false\n  }\n}\n"
}

pub fn render_workspace_agents_md(env_name: &str) -> String {
    let name = safe_env_name(env_name);
    if name == DEDICATED_ENV_NAME {
        WORKSPACE_AGENTS_MD.to_string()
    } else {
        WORKSPACE_AGENTS_MD.replace(DEDICATED_ENV_NAME, name)
    }
}

pub fn render_env_config_json(spec: &DedicatedEnvSpec) -> Option<String> {
    let provider = spec.provider.trim();
    let base_url = spec.base_url.trim();
    let model = spec.model.trim();
    if provider.is_empty() || base_url.is_empty() || model.is_empty() {
        return None;
    }
    let model_ref = format!("{provider}/{model}");
    let api_key = resolve_env_api_key(spec);
    let p_esc = json_escape(provider);
    let ref_esc = json_escape(&model_ref);
    let url_esc = json_escape(base_url);
    let model_esc = json_escape(model);
    let key_esc = json_escape(&api_key);
    let ctx_line = if spec.context_limit > 0 {
        format!("  \"context_limit\": {},\n", spec.context_limit)
    } else {
        String::new()
    };
    Some(format!(
        "{{\n\
         \x20\x20\"model\": \"{ref_esc}\",\n\
         \x20\x20\"modes\": {{\n\
         \x20\x20\x20\x20\"act\": {{\n\
         \x20\x20\x20\x20\x20\x20\"model\": \"{ref_esc}\"\n\
         \x20\x20\x20\x20}},\n\
         \x20\x20\x20\x20\"plan\": {{\n\
         \x20\x20\x20\x20\x20\x20\"model\": \"{ref_esc}\"\n\
         \x20\x20\x20\x20}}\n\
         \x20\x20}},\n\
         {ctx_line}\
         \x20\x20\"providers\": {{\n\
         \x20\x20\x20\x20\"{p_esc}\": {{\n\
         \x20\x20\x20\x20\x20\x20\"api_key\": \"{key_esc}\",\n\
         \x20\x20\x20\x20\x20\x20\"base_url\": \"{url_esc}\",\n\
         \x20\x20\x20\x20\x20\x20\"headers\": [],\n\
         \x20\x20\x20\x20\x20\x20\"model\": \"{model_esc}\",\n\
         \x20\x20\x20\x20\x20\x20\"protocol\": \"chat_completions\"\n\
         \x20\x20\x20\x20}}\n\
         \x20\x20}}\n\
         }}\n"
    ))
}

pub fn render_workspace_config_json_for(env_name: &str) -> String {
    let escaped = json_escape(safe_env_name(env_name));
    format!("{{\n  \"project\": {{\n    \"env\": \"{escaped}\"\n  }}\n}}\n")
}

pub fn ensure_dedicated_env_with_spec(workspace_dir: &Path, spec: &DedicatedEnvSpec) {
    let Some(envs_root) = opencoder_envs_root() else {
        return;
    };
    if let Err(err) = ensure_dedicated_env_with_spec_at(&envs_root, workspace_dir, spec) {
        let name = safe_env_name(&spec.env_name);
        eprintln!("xconsoler-voice: failed to provision dedicated Env '{name}': {err}");
    }
}

pub fn ensure_dedicated_env_with_spec_at(
    envs_root: &Path,
    workspace_dir: &Path,
    spec: &DedicatedEnvSpec,
) -> Result<(), String> {
    let env_name = safe_env_name(&spec.env_name);
    let env_dir = envs_root.join(env_name);
    fs::create_dir_all(&env_dir).map_err(|e| format!("create {}: {e}", env_dir.display()))?;

    write_if_changed(&env_dir.join("cli.json"), &render_cli_json(), false)?;

    let cfg_path = env_dir.join("config.json");
    match render_env_config_json(spec) {
        Some(rendered) => write_if_changed(&cfg_path, &rendered, true)?,
        None => write_if_missing(&cfg_path, "{}\n", true)?,
    }
    write_if_missing(&env_dir.join("skills.json"), render_skills_json(), false)?;

    let ws_oc_dir = workspace_dir.join(".opencoder");
    fs::create_dir_all(&ws_oc_dir).map_err(|e| format!("create {}: {e}", ws_oc_dir.display()))?;
    write_if_changed(
        &ws_oc_dir.join("config.json"),
        &render_workspace_config_json_for(env_name),
        false,
    )?;
    write_if_changed(
        &workspace_dir.join("AGENTS.md"),
        &render_workspace_agents_md(env_name),
        false,
    )?;
    Ok(())
}

pub fn extract_url_host(url: &str) -> Option<String> {
    let rest = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next()?
    } else {
        host_port.split(':').next()?
    };
    let clean = host.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

pub fn should_bypass_proxy_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    if let Ok(ip) = h.parse::<Ipv4Addr>() {
        return ip.is_loopback() || ip.is_private() || ip.is_link_local();
    }
    if let Ok(ip6) = h.parse::<Ipv6Addr>() {
        let first = ip6.segments()[0];
        let is_ula = (first & 0xfe00) == 0xfc00;
        let is_link_local = (first & 0xffc0) == 0xfe80;
        return ip6.is_loopback() || is_ula || is_link_local;
    }
    h == "localhost"
        || !h.contains('.')
        || h.ends_with(".local")
        || h.ends_with(".lan")
        || h.ends_with(".internal")
}

pub fn merge_no_proxy(existing: Option<&str>, host: &str) -> String {
    let mut entries: Vec<String> = existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if entries.is_empty() {
        entries.extend(["localhost", "127.0.0.1", "::1"].map(String::from));
    }
    if !entries.iter().any(|e| e.eq_ignore_ascii_case(host)) {
        entries.push(host.to_string());
    }
    entries.join(",")
}

pub fn apply_lan_no_proxy(cmd: &mut Command, base_url: &str) {
    let Some(host) = extract_url_host(base_url) else {
        return;
    };
    if !should_bypass_proxy_host(&host) {
        return;
    }
    let existing = std::env::var("NO_PROXY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("no_proxy")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    let merged = merge_no_proxy(existing.as_deref(), &host);
    cmd.env("NO_PROXY", &merged);
    cmd.env("no_proxy", &merged);
}

fn safe_env_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    let ok = !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        trimmed
    } else {
        DEDICATED_ENV_NAME
    }
}

fn resolve_env_api_key(spec: &DedicatedEnvSpec) -> String {
    let direct = spec.api_key.trim();
    if !direct.is_empty() {
        return direct.to_string();
    }
    let env_var = spec.api_key_env.trim();
    if !env_var.is_empty() {
        return format!("{{{env_var}}}");
    }
    for key_var in ["XCONSOLER_OPENCODER_API_KEY", "OPENCODER_API_KEY"] {
        if let Ok(val) = std::env::var(key_var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn write_if_missing(path: &Path, content: &str, private: bool) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    write_atomic(path, content, private)
}

fn write_if_changed(path: &Path, content: &str, private: bool) -> Result<(), String> {
    if let Ok(existing) = fs::read_to_string(path) {
        if existing == content {
            return Ok(());
        }
    }
    write_atomic(path, content, private)
}

fn write_atomic(path: &Path, content: &str, private: bool) -> Result<(), String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| format!("missing parent for {}", path.display()))?;
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("xc-env");
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let cand = parent.join(format!(".{base}.tmp.{pid}.{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&cand) {
            Ok(f) => break (cand, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("open {}: {e}", cand.display())),
        }
    };
    if let Err(e) = file.write_all(content.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", tmp.display()));
    }
    drop(file);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), path.display())
    })
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 32);
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_proxy_bypass_only_matches_local_and_never_hardcodes_api_key() {
        assert!(should_bypass_proxy_host("::1"));
        assert!(should_bypass_proxy_host("[::1]"));
        assert!(should_bypass_proxy_host("fe80::1"));
        assert!(should_bypass_proxy_host("fd12:3456::1"));
        assert!(!should_bypass_proxy_host("2606:4700::1"));
        assert!(!should_bypass_proxy_host("2001:4860:4860::8888"));
        assert!(should_bypass_proxy_host("192.168.31.159"));
        assert!(should_bypass_proxy_host("node03"));
        assert!(!should_bypass_proxy_host("api.openai.com"));

        let spec = default_env_spec();
        assert!(spec.api_key.is_empty());
        let json = render_env_config_json(&spec).expect("render");
        assert!(!json.contains("\"api_key\": \"orlm\""), "must not hardcode default key");
    }
}

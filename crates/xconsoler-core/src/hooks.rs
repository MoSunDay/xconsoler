//! Pluggable pure-functional platform hooks (`PlatformHooks`) and normalized
//! desktop application candidate metadata (`AppCandidateMeta`).
//!
//! Standalone `xconsoler` uses [`standalone_hooks`] backed by built-in desktop
//! scanning and clipboard modules; embedded hosts such as `linuxrui` inject
//! their own `desktop-entry` / `launch-core` / `xdg-activation-v1` closures
//! without touching core ranking or state logic.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use crate::clipboard;
use crate::exec::ExecOutcome;
use crate::launch::{self, desktop, pinyin, Outcome, Resolved};
use crate::platform::Platform;

/// Normalized application entry used by live candidate matching and launch hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppCandidateMeta {
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub exec_hint: Option<String>,
    pub icon_name: Option<String>,
    pub source: String,
    pub keywords: Vec<String>,
    pub pinyin_initials: Vec<String>,
    /// Precomputed lowercase match keys (names, id segments, exec basename,
    /// keywords, and pinyin acronyms) so per-keystroke matching stays O(N) string scans.
    pub keys: Vec<String>,
    pub no_display: bool,
}

pub type ListAppsFn = Arc<dyn Fn() -> Vec<AppCandidateMeta> + Send + Sync>;
pub type LaunchAppFn =
    Arc<dyn Fn(&AppCandidateMeta, Option<&str>) -> ExecOutcome + Send + Sync>;
pub type OpenUrlFn = Arc<dyn Fn(&str) -> ExecOutcome + Send + Sync>;
pub type CopyClipboardFn = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Pure-functional hook table injected by standalone or host runtimes.
#[derive(Clone)]
pub struct PlatformHooks {
    pub list_apps: ListAppsFn,
    pub launch_app: LaunchAppFn,
    pub open_url: OpenUrlFn,
    pub copy_clipboard: CopyClipboardFn,
}

impl fmt::Debug for PlatformHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformHooks").finish_non_exhaustive()
    }
}

/// Convert a scanned [`desktop::Entry`] into [`AppCandidateMeta`].
pub fn app_meta_from_entry(entry: &desktop::Entry) -> AppCandidateMeta {
    let exec_hint = entry
        .exec
        .as_deref()
        .and_then(|e| e.split_whitespace().next())
        .and_then(|word| Path::new(word).file_name())
        .map(|s| s.to_string_lossy().into_owned());
    // When `entry.keys` is already populated (including cached pinyin acronyms
    // from `app-scan.json`), skip recomputing pinyin tables on warm startup.
    let mut pinyin_initials = Vec::new();
    if entry.keys.is_empty() {
        for name in &entry.names {
            for ac in pinyin::acronyms(&name.to_lowercase()) {
                if !pinyin_initials.contains(&ac) {
                    pinyin_initials.push(ac);
                }
            }
        }
    }
    AppCandidateMeta {
        id: entry.id.clone(),
        name: entry.name.clone(),
        generic_name: None,
        exec_hint,
        icon_name: None,
        source: entry.path.display().to_string(),
        keywords: entry.keywords.clone(),
        pinyin_initials,
        keys: entry.keys.clone(),
        no_display: entry.no_display,
    }
}

/// Build an [`AppCandidateMeta`] from host-provided fields (e.g. `linuxrui`'s
/// `desktop-entry` scanner), automatically computing pinyin acronyms and
/// lowercase match keys so external providers stay consistent with standalone.
#[allow(clippy::too_many_arguments)]
pub fn build_app_meta(
    id: String,
    name: String,
    generic_name: Option<String>,
    exec_hint: Option<String>,
    icon_name: Option<String>,
    source: String,
    keywords: Vec<String>,
    no_display: bool,
) -> AppCandidateMeta {
    let mut keys = Vec::new();
    let mut key_seen = HashSet::new();
    let mut pinyin_initials = Vec::new();
    let mut py_seen = HashSet::new();
    let lower_id = id.to_lowercase();
    push_key(&mut keys, &mut key_seen, lower_id.clone());
    for seg in lower_id.split('.').map(str::trim).filter(|s| !s.is_empty()) {
        push_key(&mut keys, &mut key_seen, seg.to_string());
    }
    for label in std::iter::once(name.as_str()).chain(generic_name.as_deref()) {
        let lower = label.to_lowercase();
        push_key(&mut keys, &mut key_seen, lower.clone());
        let compact: String = lower.chars().filter(|c| c.is_alphanumeric()).collect();
        push_key(&mut keys, &mut key_seen, compact);
        for word in lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
            push_key(&mut keys, &mut key_seen, word.to_string());
            for ac in pinyin::acronyms(word) {
                push_key(&mut keys, &mut key_seen, ac.clone());
                if py_seen.insert(ac.clone()) {
                    pinyin_initials.push(ac);
                }
            }
        }
        for ac in pinyin::acronyms(&lower) {
            push_key(&mut keys, &mut key_seen, ac.clone());
            if py_seen.insert(ac.clone()) {
                pinyin_initials.push(ac);
            }
        }
    }
    if let Some(exec) = exec_hint.as_deref() {
        if let Some(base) = Path::new(exec).file_name() {
            push_key(&mut keys, &mut key_seen, base.to_string_lossy().to_lowercase());
        }
    }
    for kw in &keywords {
        let lower = kw.to_lowercase();
        push_key(&mut keys, &mut key_seen, lower.clone());
        for word in lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
            push_key(&mut keys, &mut key_seen, word.to_string());
            for ac in pinyin::acronyms(word) {
                push_key(&mut keys, &mut key_seen, ac.clone());
                if py_seen.insert(ac.clone()) {
                    pinyin_initials.push(ac);
                }
            }
        }
        for ac in pinyin::acronyms(&lower) {
            push_key(&mut keys, &mut key_seen, ac.clone());
            if py_seen.insert(ac.clone()) {
                pinyin_initials.push(ac);
            }
        }
    }
    AppCandidateMeta {
        id,
        name,
        generic_name,
        exec_hint,
        icon_name,
        source,
        keywords,
        pinyin_initials,
        keys,
        no_display,
    }
}

fn push_key(keys: &mut Vec<String>, seen: &mut HashSet<String>, candidate: String) {
    if candidate.chars().count() < 2 {
        return;
    }
    if seen.insert(candidate.clone()) {
        keys.push(candidate);
    }
}

fn map_launch_outcome(out: Outcome) -> ExecOutcome {
    match out {
        Outcome::Launched(msg) => ExecOutcome::Success(msg),
        Outcome::Started(msg) => ExecOutcome::Started(msg),
        Outcome::Failed(msg) => ExecOutcome::Failure(msg),
    }
}

/// Default standalone hook implementation using `xconsoler-core`'s built-in
/// desktop scanner, launcher, and native clipboard.
pub fn standalone_hooks(platform: Platform) -> PlatformHooks {
    PlatformHooks {
        list_apps: Arc::new(move || {
            desktop::scan(platform)
                .iter()
                .map(app_meta_from_entry)
                .collect()
        }),
        launch_app: Arc::new(move |meta, activation_token| {
            let resolved = Resolved {
                label: meta.name.clone(),
                source: meta.source.clone(),
                exec: meta.exec_hint.clone(),
            };
            map_launch_outcome(launch::spawn_resolved(&resolved, platform, activation_token))
        }),
        open_url: Arc::new(move |url| {
            let resolved = Resolved {
                label: url.to_string(),
                source: url.to_string(),
                exec: None,
            };
            map_launch_outcome(launch::spawn_resolved(&resolved, platform, None))
        }),
        copy_clipboard: Arc::new(clipboard::copy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_app_meta_computes_pinyin_and_exec_keys() {
        let meta = build_app_meta(
            "com.tencent.WeChat".to_string(),
            "微信".to_string(),
            Some("即时通讯".to_string()),
            Some("/opt/wechat/wechat".to_string()),
            Some("wechat".to_string()),
            "/usr/share/applications/wechat.desktop".to_string(),
            vec!["chat".to_string()],
            false,
        );
        assert!(meta.pinyin_initials.contains(&"wx".to_string()));
        assert!(meta.keys.contains(&"wx".to_string()));
        assert!(meta.keys.contains(&"wechat".to_string()));
        assert!(meta.keys.contains(&"微信".to_string()));
        assert!(meta.keys.contains(&"chat".to_string()));
    }
}

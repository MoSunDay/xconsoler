//! Chrome/Chromium bookmark import: locate the browser's `Bookmarks` file,
//! parse its JSON tree into URL entries, and turn those into concrete
//! shortcut rows (`key => url`) on an existing alias.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::alias::AliasDef;

/// Hard cap on entries imported in one run.
pub const MAX_IMPORT: usize = 300;

/// Serialises tests that touch `XC_CHROME_BOOKMARKS` (process-global env).
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One bookmark worth importing.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Bookmark title; blank titles fall back to the URL host for the key.
    pub title: String,
    /// `http`/`https` URL, never blank.
    pub url: String,
    /// Normalized parent-folder chain (`"Dev/Tools"`); empty at the top level.
    pub folder: String,
}

/// Locate this machine's Chrome/Chromium `Bookmarks` file.
///
/// `XC_CHROME_BOOKMARKS` wins when set and non-empty, even when the path does
/// not exist (the caller then reports a clear read error). Otherwise the
/// usual profile dirs are scanned: `$XDG_CONFIG_HOME/google-chrome`,
/// `~/.config/google-chrome`, `~/.config/chromium`, the Chromium snap and
/// flatpak trees, plus the macOS app-support profiles. `Default` profiles win
/// over the rest, which are tried alphabetically.
pub fn find_file() -> Option<PathBuf> {
    match std::env::var_os("XC_CHROME_BOOKMARKS") {
        Some(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => profile_bases().iter().flat_map(|b| profiles_in(b)).next(),
    }
}

/// Baseline profile dirs in scan order; the macOS entries only on macOS.
fn profile_bases() -> Vec<PathBuf> {
    let mut bases = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            bases.push(PathBuf::from(xdg).join("google-chrome"));
        }
    }
    if let Some(home) = dirs::home_dir() {
        bases.push(home.join(".config").join("google-chrome"));
        bases.push(home.join(".config").join("chromium"));
        bases.push(home.join("snap/chromium/common/chromium"));
        bases.push(home.join(".var/app/org.chromium.Chromium/config/chromium"));
        if cfg!(target_os = "macos") {
            bases.push(home.join("Library/Application Support/Google/Chrome"));
            bases.push(home.join("Library/Application Support/Chromium"));
        }
    }
    bases
}

/// Existing `<base>/<profile>/Bookmarks` files: `Default` first, then the
/// remaining profiles alphabetically.
fn profiles_in(base: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort_by_key(|n| (n != "Default", n.clone()));
    names
        .into_iter()
        .map(|n| base.join(n).join("Bookmarks"))
        .filter(|p| p.is_file())
        .collect()
}

/// Read and parse a Chrome `Bookmarks` file.
pub fn load(path: &Path) -> Result<Vec<Entry>, String> {
    let json = fs::read_to_string(path)
        .map_err(|e| format!("cannot read bookmarks {}: {e}", path.display()))?;
    parse(&json)
}

#[derive(Deserialize)]
struct BookmarksFile {
    #[serde(default, deserialize_with = "de_roots")]
    roots: BTreeMap<String, BookmarkNode>,
}

struct MaybeBookmarkNode(Option<BookmarkNode>);

impl<'de> Deserialize<'de> for MaybeBookmarkNode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MaybeVisitor;
        impl<'de> serde::de::Visitor<'de> for MaybeVisitor {
            type Value = MaybeBookmarkNode;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bookmark node object or ignored scalar")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                BookmarkNode::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(|n| MaybeBookmarkNode(Some(n)))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(MaybeBookmarkNode(None))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(MaybeBookmarkNode(None))
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(MaybeBookmarkNode(None))
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(MaybeBookmarkNode(None))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(MaybeBookmarkNode(None))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(MaybeBookmarkNode(None))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(MaybeBookmarkNode(None))
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(MaybeBookmarkNode(None))
            }
        }
        deserializer.deserialize_any(MaybeVisitor)
    }
}

fn de_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn de_roots<'de, D>(deserializer: D) -> Result<BTreeMap<String, BookmarkNode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct RootsVisitor;
    impl<'de> serde::de::Visitor<'de> for RootsVisitor {
        type Value = BTreeMap<String, BookmarkNode>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("bookmark roots map or ignored value")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = BTreeMap::new();
            while let Some((k, MaybeBookmarkNode(v))) =
                map.next_entry::<String, MaybeBookmarkNode>()?
            {
                if let Some(node) = v {
                    out.insert(k, node);
                }
            }
            Ok(out)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(BTreeMap::new())
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }
        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }
    }
    deserializer.deserialize_any(RootsVisitor)
}

#[derive(Deserialize)]
struct BookmarkNode {
    #[serde(rename = "type", default, deserialize_with = "de_null_default")]
    kind: String,
    #[serde(default, deserialize_with = "de_null_default")]
    name: String,
    #[serde(default, deserialize_with = "de_null_default")]
    url: String,
    #[serde(default, deserialize_with = "de_null_default")]
    children: Vec<BookmarkNode>,
}

/// Parse the Chrome bookmark tree into entries, in tree order.
///
/// Walks `roots` -> each root -> `children` recursively. `type == "url"`
/// nodes become entries, `type == "folder"` nodes recurse with their name
/// pushed onto the folder chain, anything else is ignored. Blank and
/// non-http(s) URLs are skipped, duplicates by URL keep the first
/// occurrence, and at most [`MAX_IMPORT`] entries are returned.
pub fn parse(json: &str) -> Result<Vec<Entry>, String> {
    let file: BookmarksFile =
        serde_json::from_str(json).map_err(|e| format!("invalid bookmarks json: {e}"))?;
    let mut out = Vec::with_capacity(MAX_IMPORT.min(64));
    let mut seen: HashSet<String> = HashSet::with_capacity(MAX_IMPORT.min(64));
    for node in file.roots.values() {
        walk(node, "", &mut seen, &mut out);
        if out.len() >= MAX_IMPORT {
            break;
        }
    }
    Ok(out)
}

/// Recurse into a folder's children, extending `folder` for sub-folders.
fn walk(
    node: &BookmarkNode,
    folder: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<Entry>,
) {
    for child in &node.children {
        if out.len() >= MAX_IMPORT {
            return;
        }
        if child.kind == "url" {
            let url = child.url.trim();
            if is_http(url) && !seen.contains(url) {
                let owned = url.to_string();
                seen.insert(owned.clone());
                out.push(Entry {
                    title: child.name.clone(),
                    url: owned,
                    folder: folder.to_string(),
                });
            }
        } else if child.kind == "folder" {
            let sub = join_folder(folder, child.name.trim());
            walk(child, &sub, seen, out);
        }
    }
}

/// True for `http`/`https` URLs, case-insensitively with zero heap allocation.
#[inline]
fn is_http(url: &str) -> bool {
    let b = url.as_bytes();
    (b.len() >= 7 && b[..7].eq_ignore_ascii_case(b"http://"))
        || (b.len() >= 8 && b[..8].eq_ignore_ascii_case(b"https://"))
}

/// Parent chain + `name`, skipping blanks; levels are joined with `/`.
fn join_folder(parent: &str, name: &str) -> String {
    if name.is_empty() {
        parent.to_string()
    } else if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// Fresh `key => url` pairs for `entries`, skipping URLs that are already
/// registered in `existing` — a re-run of the same export adds nothing and
/// never overwrites. Keys never collide with `existing` keys or with keys
/// picked earlier in the same run.
///
/// Naming order per entry: the plain slug of the title, then `<folder>-<key>`
/// (folder chain slugified) when that is free, then `<key>-2`, `<key>-3`, ...
pub fn plan(existing: &BTreeMap<String, String>, entries: &[Entry]) -> Vec<(String, String)> {
    let mut taken: HashSet<String> = existing.keys().cloned().collect();
    let mut seen: HashSet<&str> = existing.values().map(String::as_str).collect();
    let mut fresh = Vec::new();
    for entry in entries {
        if !seen.insert(entry.url.as_str()) {
            continue; // already imported (or listed twice): leave it alone
        }
        let key = base_key(&entry.title, &entry.url);
        let candidate = if !taken.contains(&key) {
            key
        } else {
            let folder = slug(&entry.folder);
            if !folder.is_empty() {
                let prefixed = format!("{folder}-{key}");
                if !taken.contains(&prefixed) {
                    prefixed
                } else {
                    numbered(&key, &taken)
                }
            } else {
                numbered(&key, &taken)
            }
        };
        taken.insert(candidate.clone());
        fresh.push((candidate, entry.url.clone()));
    }
    fresh
}

/// First free `<key>-<n>` with `n` counting up from 2.
fn numbered(key: &str, taken: &HashSet<String>) -> String {
    (2..)
        .map(|n| format!("{key}-{n}"))
        .find(|c| !taken.contains(c))
        .unwrap()
}

/// Preferred key for an entry: title slug, else the URL host without a
/// leading `www.`, else the literal `bookmark`.
fn base_key(title: &str, url: &str) -> String {
    let from_title = slug(title);
    if !from_title.is_empty() {
        return from_title;
    }
    let host = host_of(url);
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let from_host = slug(host);
    if from_host.is_empty() {
        "bookmark".to_string()
    } else {
        from_host
    }
}

/// Lowercase ASCII slug: runs of characters outside `[a-z0-9._-]` become a
/// single `-`, collapsing adjacent hyphens and falling back to empty when no
/// ASCII alphanumeric character survives (so `"百度_一下"` falls back to host).
fn slug(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_') {
            out.push(c);
        } else if c == '-' {
            if !out.is_empty() && !out.ends_with(['-', '.']) {
                out.push('-');
            }
        } else if !out.is_empty() && !out.ends_with(['-', '.']) {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(['-', '_', '.']);
    if trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
        trimmed.to_string()
    } else {
        String::new()
    }
}

/// Host part of an http(s) URL: authority up to the path, without the
/// `user@` prefix or `:port` suffix ("" when there is no authority).
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or("");
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = rest[..end].rsplit('@').next().unwrap_or("");
    host.split(':').next().unwrap_or(host).to_string()
}

/// Merge `fresh` pairs into alias `target` in `aliases`. Existing keys are
/// left untouched; returns how many pairs were actually added. `Err` when
/// `target` does not exist.
pub fn merge_into(
    aliases: &mut [AliasDef],
    target: &str,
    fresh: &[(String, String)],
) -> Result<usize, String> {
    let Some(idx) = aliases.iter().position(|d| d.name == target) else {
        return Err(format!("alias not found: {target}"));
    };
    let def = &mut aliases[idx];
    let mut added = 0;
    for (key, value) in fresh {
        if !def.shortcuts.contains_key(key) {
            def.shortcuts.insert(key.clone(), value.clone());
            added += 1;
        }
    }
    Ok(added)
}

/// Load `path`, plan against `target`'s current keys, and merge the result.
/// The entry point app code and tests share; [`find_file`] only locates the
/// file, so tests can inject a fixture path directly.
pub fn plan_and_merge(
    aliases: &mut [AliasDef],
    target: &str,
    path: &Path,
) -> Result<usize, String> {
    let entries = load(path)?;
    let idx = aliases
        .iter()
        .position(|d| d.name == target)
        .ok_or_else(|| format!("alias not found: {target}"))?;
    let planned = plan(&aliases[idx].shortcuts, &entries);
    merge_into(aliases, target, &planned)
}

#[cfg(test)]
mod tests;

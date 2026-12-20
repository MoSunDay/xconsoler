//! System font directory scanning and monospace + CJK/symbol tier selection
//! (pure Rust filesystem traversal, zero fontconfig C bindings).

use std::path::{Path, PathBuf};

const MONO_TIERS: [&str; 6] = [
    "JetBrainsMono",
    "DejaVuSansMono",
    "NotoSansMono",
    "LiberationMono",
    "UbuntuSansMono",
    "UbuntuMono",
];

const UI_TIERS: [&str; 5] = [
    "Inter",
    "DejaVuSans",
    "NotoSans",
    "Ubuntu",
    "LiberationSans",
];

const CJK_SYMBOL_TIERS: [&str; 4] = [
    "NotoSansCJK",
    "DejaVuSans",
    "DejaVuSansMono",
    "DroidSansFallback",
];

const WEIGHT_PENALTIES: [&str; 9] = [
    "Bold",
    "Italic",
    "Oblique",
    "Thin",
    "Light",
    "Medium",
    "Black",
    "DemiLight",
    "Condensed",
];

const FONT_EXTS: [&str; 3] = ["ttf", "otf", "ttc"];

/// Conventional system font directories in discovery priority order.
pub fn system_font_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
    ];
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(xdg).join("fonts"));
    } else if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/fonts"));
    }
    dirs
}

/// Scan `dirs` and pick regular monospace, UI, and CJK/symbol fallback fonts.
pub fn discover_font_paths(dirs: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut all_files = Vec::new();
    for dir in dirs {
        walk_fonts(dir, 0, &mut all_files);
    }
    let mut mono = pick_by_tiers(&all_files, &MONO_TIERS);
    for fallback in pick_by_tiers(&all_files, &CJK_SYMBOL_TIERS) {
        if !mono.contains(&fallback) {
            mono.push(fallback);
        }
    }
    let mut ui = pick_by_tiers(&all_files, &UI_TIERS);
    for fallback in pick_by_tiers(&all_files, &CJK_SYMBOL_TIERS) {
        if !ui.contains(&fallback) {
            ui.push(fallback);
        }
    }
    if ui.is_empty() {
        ui = mono.clone();
    }
    (mono, ui)
}

fn walk_fonts(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_fonts(&path, depth + 1, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| FONT_EXTS.iter().any(|ok| ok.eq_ignore_ascii_case(e)))
        {
            out.push(path);
        }
    }
}

fn pick_by_tiers(files: &[PathBuf], tiers: &[&str]) -> Vec<PathBuf> {
    let mut picked: Vec<PathBuf> = Vec::new();
    for tier in tiers {
        let tier_low = tier.to_ascii_lowercase();
        let mut cands: Vec<(usize, String, PathBuf)> = files
            .iter()
            .filter(|f| !picked.contains(*f))
            .filter_map(|f| {
                let name = f.file_name()?.to_str()?;
                let norm: String = name
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if !norm.contains(&tier_low) {
                    return None;
                }
                let penalty = WEIGHT_PENALTIES.iter().filter(|m| name.contains(*m)).count();
                Some((penalty, name.to_string(), f.clone()))
            })
            .collect();
        cands.sort();
        if let Some((_, _, path)) = cands.into_iter().next() {
            picked.push(path);
        }
    }
    picked
}

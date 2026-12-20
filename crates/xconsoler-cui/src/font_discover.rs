//! System font directory scanning and monospace + CJK/symbol tier selection
//! across Linux and macOS (pure Rust filesystem traversal, zero fontconfig/CoreText C bindings).

use std::path::{Path, PathBuf};

const MONO_TIERS: [&str; 10] = [
    "JetBrainsMono",
    "SFMono",
    "Menlo",
    "Monaco",
    "DejaVuSansMono",
    "NotoSansMono",
    "LiberationMono",
    "UbuntuSansMono",
    "UbuntuMono",
    "Courier",
];

const UI_TIERS: [&str; 9] = [
    "SFNS",
    "SFPro",
    "Inter",
    "HelveticaNeue",
    "PingFang",
    "DejaVuSans",
    "NotoSans",
    "Ubuntu",
    "LiberationSans",
];

const CJK_SYMBOL_TIERS: [&str; 9] = [
    "PingFang",
    "HiraginoSansGB",
    "HiraginoSans",
    "STHeiti",
    "NotoSansCJK",
    "AppleSymbols",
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

/// Conventional system font directories in discovery priority order
/// (supports both macOS `/System/Library/Fonts`, `/Library/Fonts`,
/// `~/Library/Fonts` and Linux `/usr/share/fonts`, `~/.local/share/fonts`).
pub fn system_font_dirs() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let mut dirs = vec![
            PathBuf::from("/System/Library/Fonts"),
            PathBuf::from("/System/Library/Fonts/Supplemental"),
            PathBuf::from("/Library/Fonts"),
        ];
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            dirs.push(PathBuf::from(home).join("Library/Fonts"));
        }
        return dirs;
    }
    let mut dirs = vec![
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
    ];
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(xdg).join("fonts"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_macos_font_tiers_with_cjk_fallback() {
        let dir = std::env::temp_dir().join(format!("xc-macos-fonts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "SFMono-Regular.otf",
            "SFMono-Bold.otf",
            "Menlo.ttc",
            "SFNS.ttf",
            "PingFang.ttc",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let (mono, ui) = discover_font_paths(std::slice::from_ref(&dir));
        assert!(mono[0].ends_with("SFMono-Regular.otf"), "{mono:?}");
        assert!(mono.iter().any(|p| p.ends_with("PingFang.ttc")), "{mono:?}");
        assert!(ui[0].ends_with("SFNS.ttf"), "{ui:?}");
        assert!(ui.iter().any(|p| p.ends_with("PingFang.ttc")), "{ui:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

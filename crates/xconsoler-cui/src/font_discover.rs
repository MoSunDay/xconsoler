//! System font directory scanning and monospace + CJK/symbol tier selection
//! across Linux and macOS (pure Rust filesystem traversal, zero fontconfig/CoreText C bindings).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MONO_TIERS: [&str; 13] = [
    "JetBrainsMono",
    "SFMono",
    "Menlo",
    "Monaco",
    "FiraCode",
    "Hack",
    "Iosevka",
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

const CJK_TIERS: [&str; 8] = [
    "PingFang",
    "HiraginoSansGB",
    "STHeiti",
    "NotoSansCJK",
    "SourceHanSans",
    "WenQuanYi",
    "wqy",
    "DroidSansFallback",
];

const SYMBOL_TIERS: [&str; 3] = ["AppleSymbols", "DejaVuSans", "DejaVuSansMono"];

const WEIGHT_PENALTIES: [&str; 14] = [
    "bold",
    "italic",
    "oblique",
    "thin",
    "light",
    "medium",
    "black",
    "demilight",
    "condensed",
    "semibold",
    "extrabold",
    "heavy",
    "-b.",
    "-i.",
];

const FONT_EXTS: [&str; 4] = ["ttf", "otf", "ttc", "otc"];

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

struct IndexedFont {
    norm: String,
    penalty: usize,
    name: String,
    path: PathBuf,
}

/// Scan `dirs` and pick a minimal, high-coverage set of fonts: at most
/// 1 primary font + 1 CJK fallback + 1 symbol fallback per role, keeping
/// cold-start file I/O and resident memory minimal.
pub fn discover_font_paths(dirs: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if let Some(hit) = crate::font_cache::lookup_discovered(dirs) {
        return hit;
    }
    let mut all_files = Vec::new();
    let mut visited_dirs: HashSet<(u64, u64)> = HashSet::new();
    for dir in dirs {
        walk_fonts(dir, 0, &mut visited_dirs, &mut all_files);
    }
    let cjk = pick_first_tier(&all_files, &CJK_TIERS, false);
    let sym = pick_first_tier(&all_files, &SYMBOL_TIERS, false);

    // Place the lightweight symbol font BEFORE the 19–50 MB CJK `.ttc` so
    // prompt/UI glyphs (`❯`, `↻`, `✓`, `✗`, `·`, `…`) resolve on Frame 1
    // without triggering synchronous CJK `.ttc` loading.
    let mut mono = Vec::with_capacity(3);
    if let Some(p) = pick_first_tier(&all_files, &MONO_TIERS, false) {
        mono.push(p);
    }
    push_unique(&mut mono, sym.as_ref());
    push_unique(&mut mono, cjk.as_ref());

    let mut ui = Vec::with_capacity(3);
    if let Some(p) = pick_first_tier(&all_files, &UI_TIERS, true) {
        ui.push(p);
    }
    push_unique(&mut ui, sym.as_ref());
    push_unique(&mut ui, cjk.as_ref());

    if mono.is_empty() {
        if let Some(best) = all_files.iter().min_by_key(|f| (f.penalty, f.name.len())) {
            mono.push(best.path.clone());
        }
    }
    if ui.is_empty() {
        ui = mono.clone();
    }
    crate::font_cache::store_discovered(dirs, &mono, &ui);
    (mono, ui)
}

fn push_unique(dst: &mut Vec<PathBuf>, path: Option<&PathBuf>) {
    if let Some(p) = path {
        if !dst.contains(p) {
            dst.push(p.clone());
        }
    }
}

fn walk_fonts(
    dir: &Path,
    depth: u8,
    visited_dirs: &mut HashSet<(u64, u64)>,
    out: &mut Vec<IndexedFont>,
) {
    if depth > 4 {
        return;
    }
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(dir) {
        use std::os::unix::fs::MetadataExt;
        if !visited_dirs.insert((meta.dev(), meta.ino())) {
            return;
        }
    }
    #[cfg(not(unix))]
    let _ = &visited_dirs;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let ft = entry.file_type().ok();
        let is_dir = ft
            .map(|t| t.is_dir() || (t.is_symlink() && path.is_dir()))
            .unwrap_or(false);
        if is_dir {
            walk_fonts(&path, depth + 1, visited_dirs, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| FONT_EXTS.iter().any(|ok| ok.eq_ignore_ascii_case(e)))
            && (ft.is_some_and(|t| t.is_file()) || path.is_file())
        {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                let name_low = name.to_ascii_lowercase();
                let norm: String = name_low
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect();
                let mut penalty = WEIGHT_PENALTIES
                    .iter()
                    .filter(|m| name_low.contains(*m))
                    .count();
                if name_low.contains("-bi.") || name_low.contains("-ri.") {
                    penalty += 1;
                }
                out.push(IndexedFont {
                    norm,
                    penalty,
                    name: name.to_string(),
                    path,
                });
            }
        }
    }
}

fn pick_first_tier(files: &[IndexedFont], tiers: &[&str], prefer_proportional_ui: bool) -> Option<PathBuf> {
    for tier in tiers {
        let tier_low = tier.to_ascii_lowercase();
        let mut best: Option<(usize, &IndexedFont)> = None;
        for f in files {
            if !f.norm.contains(&tier_low) {
                continue;
            }
            let mut pen = f.penalty;
            if prefer_proportional_ui
                && (f.norm.contains("mono")
                    || f.norm.contains("cjk")
                    || f.norm.contains("symbol")
                    || f.norm.contains("emoji"))
            {
                pen += 4;
            }
            if best.is_none_or(|(bp, bf)| (pen, &f.name) < (bp, &bf.name)) {
                best = Some((pen, f));
            }
        }
        if let Some((_, found)) = best {
            return Some(found.path.clone());
        }
    }
    None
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
            "HiraginoSansGB.ttc",
            "AppleSymbols.ttf",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let (mono, ui) = discover_font_paths(std::slice::from_ref(&dir));
        assert_eq!(mono.len(), 3, "capped to 1 primary + 1 CJK + 1 symbol: {mono:?}");
        assert!(mono[0].ends_with("SFMono-Regular.otf"), "{mono:?}");
        assert!(mono.iter().any(|p| p.ends_with("PingFang.ttc")), "{mono:?}");
        assert!(ui[0].ends_with("SFNS.ttf"), "{ui:?}");
        assert!(ui.iter().any(|p| p.ends_with("PingFang.ttc")), "{ui:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Pure row-model projection and matched-character highlighting for the CUI
//! candidate list and `:`/`/` command palette.

use xconsoler_core::alias;
use xconsoler_core::commands;
use xconsoler_core::exec;
use xconsoler_core::matcher::Candidate;
use xconsoler_core::matcher_app;
use xconsoler_core::state::App;

use crate::scene::HitTarget;
use crate::theme::{CuiTheme, Rgba};

/// Normalized CUI list row shared by candidates and command-palette entries.
pub(crate) struct RowView {
    pub glyph: &'static str,
    pub glyph_color: Rgba,
    pub primary: String,
    pub secondary: String,
    pub target: HitTarget,
}

/// Build `(section_title, rows, selected_index, highlight_query)` from `app`
/// reusing precomputed `cands`.
pub(crate) fn collect_rows_with_candidates(
    app: &App,
    cands: &[Candidate],
    theme: &CuiTheme,
) -> (String, Vec<RowView>, usize, String) {
    let p = theme.palette;
    if let Some(sel) = app.palette {
        let items = commands::palette_items(&app.input);
        let total = items.len();
        let selected = sel.min(total.saturating_sub(1));
        let query = if app.input.starts_with(':') || app.input.starts_with('/') {
            app.input.trim().to_string()
        } else {
            String::new()
        };
        let rows = items
            .into_iter()
            .enumerate()
            .map(|(i, spec)| RowView {
                glyph: ":",
                glyph_color: p.warn,
                primary: spec.token.to_string(),
                secondary: spec.desc.to_string(),
                target: HitTarget::PaletteRow(i),
            })
            .collect();
        return (format!("commands · {total}"), rows, selected, query);
    }

    let total = cands.len();
    let selected = if app.cursor < total { app.cursor } else { 0 };
    let title = format_candidate_title(app, cands);
    let query = highlight_token(app);
    let rows = cands
        .iter()
        .enumerate()
        .map(|(i, c)| build_candidate_row(app, i, c, theme))
        .collect();
    (title, rows, selected, query)
}

fn format_candidate_title(app: &App, cands: &[Candidate]) -> String {
    if app.input.trim().is_empty() {
        return format!("recent · {}", cands.len());
    }
    let (mut hist, mut apps, mut sc) = (0usize, 0usize, 0usize);
    for c in cands {
        match c {
            Candidate::History { .. } => hist += 1,
            Candidate::App { .. } => apps += 1,
            Candidate::Shortcut { .. } => sc += 1,
        }
    }
    let mut parts = Vec::with_capacity(3);
    if hist > 0 {
        parts.push(format!("{hist} hist"));
    }
    if apps > 0 {
        parts.push(format!("{apps} app"));
    }
    if sc > 0 {
        parts.push(format!("{sc} shortcut"));
    }
    if parts.is_empty() {
        format!("matches · {}", cands.len())
    } else {
        format!("matches · {}", parts.join(" · "))
    }
}

fn highlight_token(app: &App) -> String {
    if let Some((_, rest)) = matcher_app::split_app_alias_query(&app.aliases, &app.input) {
        let r = rest.trim();
        if !r.is_empty() {
            return r.to_string();
        }
    }
    app.input.trim().to_string()
}

fn build_candidate_row(app: &App, idx: usize, cand: &Candidate, theme: &CuiTheme) -> RowView {
    let p = theme.palette;
    match cand {
        Candidate::History { idx: hidx } => match app.store.history.get(*hidx) {
            Some(entry) => {
                let def = alias::resolve(&app.aliases, &entry.alias);
                let label = def.map(alias::entry_label).unwrap_or(entry.alias.as_str());
                let raw = entry.input();
                let primary = if raw.is_empty() {
                    label.to_string()
                } else {
                    format!("{label} {raw}")
                };
                let resolved = def
                    .map(|d| exec::resolve_shortcuts(d, &raw))
                    .filter(|v| !v.is_empty() && v != &raw)
                    .unwrap_or_else(|| "history".to_string());
                RowView {
                    glyph: "↻",
                    glyph_color: p.text_muted,
                    primary,
                    secondary: resolved,
                    target: HitTarget::CandidateRow(idx),
                }
            }
            None => RowView {
                glyph: "↻",
                glyph_color: p.text_muted,
                primary: "…".to_string(),
                secondary: String::new(),
                target: HitTarget::CandidateRow(idx),
            },
        },
        Candidate::Shortcut { alias: aname, key } => RowView {
            glyph: "↳",
            glyph_color: p.warn,
            primary: format!("{aname} {key}"),
            secondary: alias::resolve(&app.aliases, aname)
                .and_then(|d| d.shortcuts.get(key))
                .cloned()
                .unwrap_or_default(),
            target: HitTarget::CandidateRow(idx),
        },
        Candidate::App {
            id, name, detail, ..
        } => RowView {
            glyph: "◈",
            glyph_color: p.ok,
            primary: name.clone(),
            secondary: if detail.is_empty() || detail.eq_ignore_ascii_case(name) {
                id.clone()
            } else {
                detail.clone()
            },
            target: HitTarget::CandidateRow(idx),
        },
    }
}

/// Compute per-char highlight flags for `query` inside `text` (case-insensitive
/// contiguous substring preferred, falling back to subsequence matching).
pub(crate) fn matched_char_mask(query: &str, text: &str) -> Vec<bool> {
    let t_chars: Vec<char> = text.chars().collect();
    let mut mask = vec![false; t_chars.len()];
    let q_low: Vec<char> = query
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if q_low.is_empty() || t_chars.is_empty() {
        return mask;
    }
    let t_low: Vec<char> = t_chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    if q_low.len() <= t_low.len() {
        for start in 0..=(t_low.len() - q_low.len()) {
            if t_low[start..start + q_low.len()] == q_low[..] {
                mask[start..start + q_low.len()].fill(true);
                return mask;
            }
        }
    }
    let mut qi = 0;
    let mut hits = Vec::with_capacity(q_low.len());
    for (ti, &ch) in t_low.iter().enumerate() {
        if qi < q_low.len() && ch == q_low[qi] {
            hits.push(ti);
            qi += 1;
        }
    }
    if qi == q_low.len() {
        for ti in hits {
            mask[ti] = true;
        }
    }
    mask
}

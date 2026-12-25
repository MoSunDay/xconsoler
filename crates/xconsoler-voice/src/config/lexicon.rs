//! Lightweight read-only personal lexicon loader for ASR hotwords and
//! O(L) single-pass compact 8-byte flat CSR byte-Trie L1 alias correction with
//! a 512-byte 1-load `lead_pair16` filter and 4-byte unrolled ASCII fast-skip.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
struct BuildNode {
    edges: Vec<(u8, u32)>,
    terminal: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
struct FlatNode {
    edge_start: u32,
    edge_len: u16,
    /// `u16::MAX` means no terminal rule at this node; otherwise index into `alias_rules`.
    terminal: u16,
}

/// Immutable lexicon snapshot shared across live/final ASR threads.
#[derive(Debug, Clone)]
pub struct VoiceLexicon {
    pub hotwords: Vec<String>,
    pub alias_rules: Vec<(String, String)>,
    lead_pair16: [u16; 256],
    flat_nodes: Vec<FlatNode>,
    flat_edges: Vec<(u8, u32)>,
}

impl Default for VoiceLexicon {
    fn default() -> Self {
        VoiceLexicon {
            hotwords: Vec::new(),
            alias_rules: Vec::new(),
            lead_pair16: [0u16; 256],
            flat_nodes: Vec::new(),
            flat_edges: Vec::new(),
        }
    }
}

pub fn load_default_lexicon() -> Option<Arc<VoiceLexicon>> {
    for path in candidate_lexicon_paths() {
        if path.is_file() {
            if let Ok(raw) = fs::read_to_string(&path) {
                let lex = parse_lexicon_tsv(&raw);
                if !lex.hotwords.is_empty() || !lex.alias_rules.is_empty() {
                    return Some(Arc::new(lex));
                }
            }
        }
    }
    None
}

pub fn parse_lexicon_tsv(raw: &str) -> VoiceLexicon {
    let mut ranked: Vec<(bool, u32, String)> = Vec::new();
    let mut alias_rules: Vec<(String, String)> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let term = cols.first().map(|s| s.trim()).unwrap_or("");
        if term.is_empty() {
            continue;
        }
        let aliases_raw = cols.get(2).map(|s| s.trim()).unwrap_or("");
        let scopes = cols.get(3).map(|s| s.trim()).unwrap_or("voice_asr");
        let priority = cols
            .get(4)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(100);
        let pinned = cols
            .get(5)
            .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);

        let voice_enabled = scopes.is_empty()
            || scopes
                .split(',')
                .any(|sc| matches!(sc.trim(), "voice_asr" | "voice" | "all" | "*"));
        if !voice_enabled {
            continue;
        }
        ranked.push((pinned, priority, term.to_string()));
        for alias in aliases_raw.split([',', '，', '|']) {
            let a = alias.trim();
            if a.chars().count() >= 2 && a != term {
                alias_rules.push((a.to_string(), term.to_string()));
                let simplified = crate::t2s::to_simplified(a);
                if simplified != a && simplified != term && simplified.chars().count() >= 2 {
                    alias_rules.push((simplified, term.to_string()));
                }
            }
        }
    }

    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let mut seen_hotwords = HashSet::with_capacity(ranked.len());
    let mut hotwords = Vec::with_capacity(ranked.len());
    for (_, _, term) in ranked {
        if seen_hotwords.insert(term.clone()) {
            hotwords.push(term);
        }
    }
    alias_rules.sort_by(|a, b| {
        b.0.chars()
            .count()
            .cmp(&a.0.chars().count())
            .then_with(|| a.0.cmp(&b.0))
    });
    alias_rules.dedup_by(|a, b| a.0 == b.0);
    if alias_rules.len() >= usize::from(u16::MAX) {
        alias_rules.truncate(usize::from(u16::MAX) - 1);
    }

    let (lead_pair16, flat_nodes, flat_edges) = build_flat_alias_trie(&alias_rules);

    VoiceLexicon {
        hotwords,
        alias_rules,
        lead_pair16,
        flat_nodes,
        flat_edges,
    }
}

fn build_flat_alias_trie(
    rules: &[(String, String)],
) -> ([u16; 256], Vec<FlatNode>, Vec<(u8, u32)>) {
    let mut lead_pair16 = [0u16; 256];
    if rules.is_empty() {
        return (lead_pair16, Vec::new(), Vec::new());
    }
    let mut nodes = vec![BuildNode::default()];
    for (rule_idx, (alias, _)) in rules.iter().enumerate() {
        let bytes = alias.as_bytes();
        if bytes.len() < 2 {
            continue;
        }
        lead_pair16[usize::from(bytes[0])] |= 1u16 << (bytes[1] & 15);
        let mut cur = 0usize;
        for &b in bytes {
            let next = match nodes[cur].edges.binary_search_by_key(&b, |&(eb, _)| eb) {
                Ok(pos) => nodes[cur].edges[pos].1 as usize,
                Err(ins) => {
                    let id = nodes.len() as u32;
                    nodes.push(BuildNode::default());
                    nodes[cur].edges.insert(ins, (b, id));
                    id as usize
                }
            };
            cur = next;
        }
        if nodes[cur].terminal.is_none() {
            nodes[cur].terminal = Some(rule_idx as u32);
        }
    }

    let total_edges: usize = nodes.iter().map(|n| n.edges.len()).sum();
    let mut flat_nodes = Vec::with_capacity(nodes.len());
    let mut flat_edges = Vec::with_capacity(total_edges);
    for n in nodes {
        let edge_start = flat_edges.len() as u32;
        let edge_len = n.edges.len() as u16;
        flat_edges.extend_from_slice(&n.edges);
        flat_nodes.push(FlatNode {
            edge_start,
            edge_len,
            terminal: n.terminal.map_or(u16::MAX, |t| t as u16),
        });
    }
    (lead_pair16, flat_nodes, flat_edges)
}

#[inline(always)]
fn lookup_longest_flat(
    nodes: &[FlatNode],
    edges: &[(u8, u32)],
    bytes: &[u8],
) -> Option<(usize, usize)> {
    let mut cur = 0usize;
    let mut best: Option<(usize, usize)> = None;
    for (i, &b) in bytes.iter().enumerate() {
        let node = nodes[cur];
        let start = node.edge_start as usize;
        let len = usize::from(node.edge_len);
        let next = if len == 1 {
            let e = edges[start];
            (e.0 == b).then_some(e.1)
        } else if len <= 16 {
            edges[start..start + len]
                .iter()
                .find(|&&(eb, _)| eb == b)
                .map(|&(_, id)| id)
        } else {
            let slice = &edges[start..start + len];
            slice
                .binary_search_by_key(&b, |&(eb, _)| eb)
                .ok()
                .map(|pos| slice[pos].1)
        };
        let Some(next_id) = next else {
            break;
        };
        cur = next_id as usize;
        let term = nodes[cur].terminal;
        if term != u16::MAX {
            best = Some((i + 1, usize::from(term)));
        }
    }
    best
}

fn apply_lexicon_to_str(lex: &VoiceLexicon, text: &str) -> String {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || lex.flat_nodes.is_empty() {
        return text.to_string();
    }
    let table = &lex.lead_pair16;
    let mut out: Option<Vec<u8>> = None;
    let mut span_start = 0usize;
    let mut pos = 0usize;
    let limit = bytes.len() - 1;
    // Boundary-free raw-byte 8-wide scan: valid UTF-8 aliases never begin with
    // continuation bytes (`0x80..=0xBF`), so `table[0x80..=0xBF]` is identically 0.
    while pos < limit {
        while pos + 8 <= limit {
            let m = table[usize::from(bytes[pos])]
                | table[usize::from(bytes[pos + 1])]
                | table[usize::from(bytes[pos + 2])]
                | table[usize::from(bytes[pos + 3])]
                | table[usize::from(bytes[pos + 4])]
                | table[usize::from(bytes[pos + 5])]
                | table[usize::from(bytes[pos + 6])]
                | table[usize::from(bytes[pos + 7])];
            if m == 0 {
                pos += 8;
                continue;
            }
            break;
        }
        if pos >= limit {
            break;
        }
        let b0 = bytes[pos];
        let mask = table[usize::from(b0)];
        if mask != 0 && ((mask >> (bytes[pos + 1] & 15)) & 1) != 0 {
            if let Some((mlen, rule_idx)) =
                lookup_longest_flat(&lex.flat_nodes, &lex.flat_edges, &bytes[pos..])
            {
                let buf = out.get_or_insert_with(|| Vec::with_capacity(bytes.len() + 16));
                buf.extend_from_slice(&bytes[span_start..pos]);
                buf.extend_from_slice(lex.alias_rules[rule_idx].1.as_bytes());
                pos += mlen;
                span_start = pos;
                continue;
            }
        }
        pos += 1;
    }
    match out {
        Some(mut buf) => {
            buf.extend_from_slice(&bytes[span_start..]);
            // SAFETY: `text` and all replacement terms are valid UTF-8, and matches
            // start/end strictly on UTF-8 boundaries.
            unsafe { String::from_utf8_unchecked(buf) }
        }
        None => text.to_string(),
    }
}

thread_local! {
    static T2S_SCRATCH: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(512));
}

pub fn postprocess_transcript(
    lexicon_correction: bool,
    lexicon: Option<&VoiceLexicon>,
    raw: &str,
) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let simplifier = crate::t2s::global();
    // Fast stack-buffered path for short utterances (`<= 384` bytes): zero TLS,
    // zero `RefCell`, and zero intermediate heap allocation.
    if trimmed.len() <= 384 {
        let mut stack_buf = [std::mem::MaybeUninit::<u8>::uninit(); 512];
        match crate::t2s::simplify_into_stack(simplifier, trimmed, &mut stack_buf) {
            crate::t2s::StackSimplify::Changed(w) => {
                // SAFETY: `simplify_into_stack` initialized `0..w` with valid UTF-8.
                let simplified = unsafe {
                    let slice = std::slice::from_raw_parts(stack_buf.as_ptr() as *const u8, w);
                    std::str::from_utf8_unchecked(slice)
                };
                if !lexicon_correction {
                    return simplified.to_string();
                }
                return match lexicon {
                    Some(lex) if !lex.flat_nodes.is_empty() => {
                        apply_lexicon_to_str(lex, simplified)
                    }
                    _ => simplified.to_string(),
                };
            }
            crate::t2s::StackSimplify::Unchanged => {
                if !lexicon_correction {
                    return trimmed.to_string();
                }
                return match lexicon {
                    Some(lex) if !lex.flat_nodes.is_empty() => apply_lexicon_to_str(lex, trimmed),
                    _ => trimmed.to_string(),
                };
            }
            crate::t2s::StackSimplify::Fallback => {}
        }
    }
    T2S_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let changed = crate::t2s::simplify_into_vec(simplifier, trimmed, &mut scratch);
        let simplified = if changed {
            // SAFETY: `trimmed` and OpenCC tables are valid UTF-8.
            unsafe { std::str::from_utf8_unchecked(&scratch) }
        } else {
            trimmed
        };
        if !lexicon_correction {
            return simplified.to_string();
        }
        match lexicon {
            Some(lex) if !lex.flat_nodes.is_empty() => apply_lexicon_to_str(lex, simplified),
            _ => simplified.to_string(),
        }
    })
}

fn candidate_lexicon_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            out.push(
                home.join("Library")
                    .join("Application Support")
                    .join("xconsoler")
                    .join("lexicon.tsv"),
            );
            out.push(
                home.join("Library")
                    .join("Application Support")
                    .join("ior")
                    .join("lexicon.tsv"),
            );
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            let base = PathBuf::from(xdg);
            out.push(base.join("xconsoler/lexicon.tsv"));
            out.push(base.join("fcitx5/ior/lexicon.tsv"));
            out.push(base.join("ior/lexicon.tsv"));
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let base = home.join(".local/share");
        out.push(base.join("xconsoler/lexicon.tsv"));
        out.push(base.join("fcitx5/ior/lexicon.tsv"));
        out.push(base.join("ior/lexicon.tsv"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tsv_hotwords_and_replaces_aliases() {
        let tsv = "# ior lexicon v1\nOpenCoder\t\t欧盆口德,open coder\tvoice_asr\t200\ttrue\t\nWayfire\t\t歪火\tvoice_asr\t100\tfalse\t\n";
        let lex = parse_lexicon_tsv(tsv);
        assert_eq!(lex.hotwords, vec!["OpenCoder", "Wayfire"]);
        let fixed = postprocess_transcript(true, Some(&lex), "讓歐盆口德打開歪火");
        assert_eq!(fixed, "让OpenCoder打开Wayfire");

        let chain_tsv = "bb\t\taa\tvoice_asr\t100\tfalse\t\ncc\t\tbb\tvoice_asr\t100\tfalse\t\n";
        let chain_lex = parse_lexicon_tsv(chain_tsv);
        assert_eq!(
            postprocess_transcript(true, Some(&chain_lex), "aa bb"),
            "bb cc"
        );

        let trad_tsv = "OpenCoder\t\t瀏覽器助手\tvoice_asr\t100\tfalse\t\n";
        let trad_lex = parse_lexicon_tsv(trad_tsv);
        assert_eq!(
            postprocess_transcript(true, Some(&trad_lex), "打開瀏覽器助手"),
            "打开OpenCoder"
        );
    }
}

//! Thread-local pre-sorted 2-byte prefix + exact-name + 64-bit char-mask index
//! for live desktop application ranking (`matcher_app`).
//!
//! - Apps are pre-sorted once by `(no_display, name_lower, id)`.
//! - `exact_name_buckets` resolves all score-5 exact name/generic matches in O(1).
//! - `prefix2_buckets[(b0, b1)]` (plus `short_key_apps` for 1-char keys) holds
//!   every score-4/3 candidate in pre-sorted tiebreak order, enabling an exact
//!   early-stop as soon as `limit` score>=4 matches are collected!
//! - Phase 2 rejects ~90%+ of remaining apps with one 64-bit `char_masks` AND.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::hooks::AppCandidateMeta;

pub(crate) struct AppSearchIndex {
    ptr: usize,
    len: usize,
    fp: u64,
    first_byte_buckets: Vec<Vec<u16>>,
    prefix2_buckets: HashMap<u16, Vec<u16>>,
    exact_name_buckets: HashMap<u64, Vec<u16>>,
    exact_key_buckets: HashMap<u64, Vec<u16>>,
    short_key_apps: Vec<u16>,
    char_masks: Vec<u64>,
}

thread_local! {
    static APP_INDEX: RefCell<Option<AppSearchIndex>> = const { RefCell::new(None) };
}

/// 64-bit ASCII + non-ASCII character presence bitmask for O(1) candidate rejection.
#[inline]
pub(crate) fn str_char_mask(s: &str) -> u64 {
    let mut mask = 0u64;
    for &b in s.as_bytes() {
        mask |= byte_mask_bit(b);
    }
    mask
}

#[inline(always)]
fn byte_mask_bit(b: u8) -> u64 {
    if b >= 0x80 {
        return 1u64 << 63;
    }
    let lb = b.to_ascii_lowercase();
    match lb {
        b'a'..=b'z' => 1u64 << (lb - b'a'),
        b'0'..=b'9' => 1u64 << (26 + (lb - b'0')),
        b'.' => 1u64 << 36,
        b'-' => 1u64 << 37,
        b'_' => 1u64 << 38,
        b' ' => 1u64 << 39,
        b'/' => 1u64 << 40,
        _ => 1u64 << 41,
    }
}

#[inline]
pub(crate) fn hash_str_ci(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    if s.is_ascii() {
        for &b in s.as_bytes() {
            h ^= b.to_ascii_lowercase() as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    } else {
        for c in s.chars().flat_map(char::to_lowercase) {
            h ^= c as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

#[inline(always)]
fn prefix2_key(b0: u8, b1: u8) -> u16 {
    ((b0 as u16) << 8) | (b1 as u16)
}

#[inline(always)]
fn fold_app_meta(m: &AppCandidateMeta) -> u64 {
    let (g_ptr, g_len) = match m.generic_name.as_deref() {
        Some(g) => (g.as_ptr() as usize as u64, g.len() as u64),
        None => (0, 0),
    };
    let (e_ptr, e_len) = match m.exec_hint.as_deref() {
        Some(e) => (e.as_ptr() as usize as u64, e.len() as u64),
        None => (0, 0),
    };
    (m.id.as_ptr() as usize as u64)
        ^ (m.name.as_ptr() as usize as u64).rotate_left(17)
        ^ (m.keys.as_ptr() as usize as u64).rotate_left(29)
        ^ (m.pinyin_initials.as_ptr() as usize as u64).rotate_left(41)
        ^ (m.source.as_ptr() as usize as u64).rotate_left(47)
        ^ g_ptr.rotate_left(53)
        ^ e_ptr.rotate_left(11)
        ^ ((m.id.len() as u64) << 48)
        ^ ((m.name.len() as u64) << 36)
        ^ ((m.keys.len() as u64) << 24)
        ^ ((m.pinyin_initials.len() as u64) << 18)
        ^ ((m.source.len() as u64) << 12)
        ^ (g_len << 6)
        ^ (e_len << 2)
        ^ u64::from(m.no_display)
}

pub(crate) fn apps_fingerprint(apps: &[AppCandidateMeta]) -> u64 {
    let seed: u64 = (apps.as_ptr() as usize as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (apps.len() as u64);
    let (mut h0, mut h1, mut h2, mut h3) = (
        seed,
        seed.rotate_left(13) ^ 0x517c_c1b7_2722_0a95,
        seed.rotate_left(29) ^ 0x94d0_49bb_1331_11eb,
        seed.rotate_left(47) ^ 0xbf58_476d_1ce4_e5b9,
    );
    let (chunks, rem) = apps.as_chunks::<4>();
    for g in chunks {
        h0 = h0.rotate_left(7) ^ fold_app_meta(&g[0]);
        h1 = h1.rotate_left(7) ^ fold_app_meta(&g[1]);
        h2 = h2.rotate_left(7) ^ fold_app_meta(&g[2]);
        h3 = h3.rotate_left(7) ^ fold_app_meta(&g[3]);
    }
    let mut h = h0 ^ h1.rotate_left(11) ^ h2.rotate_left(23) ^ h3.rotate_left(37);
    for m in rem {
        h = h.rotate_left(7) ^ fold_app_meta(m);
    }
    h
}

fn build_index(apps: &[AppCandidateMeta], fp: u64) -> AppSearchIndex {
    // Pre-sort app indices by canonical tiebreak `(no_display, name_lower, id)`
    // so every bucket inherits exact tiebreak order at zero runtime cost.
    let mut order: Vec<(bool, String, usize)> = apps
        .iter()
        .enumerate()
        .map(|(i, m)| (m.no_display, m.name.to_lowercase(), i))
        .collect();
    order.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| apps[a.2].id.cmp(&apps[b.2].id))
    });

    let mut first_byte_buckets: Vec<Vec<u16>> = (0..128).map(|_| Vec::new()).collect();
    let mut prefix2_buckets: HashMap<u16, Vec<u16>> = HashMap::with_capacity(256);
    let mut exact_name_buckets: HashMap<u64, Vec<u16>> = HashMap::with_capacity(apps.len());
    let mut exact_key_buckets: HashMap<u64, Vec<u16>> = HashMap::with_capacity(apps.len() * 4);
    let mut short_key_apps: Vec<u16> = Vec::new();
    let mut char_masks: Vec<u64> = vec![0u64; apps.len()];
    let mut seen_p2: Vec<u16> = Vec::with_capacity(16);

    for (_, _, idx) in order {
        let m = &apps[idx];
        let app_idx = idx as u16;
        let mut seen_b0 = [0u64; 2];
        seen_p2.clear();
        let mut has_short_key = false;
        let mut mask = 0u64;

        let name_t = m.name.trim();
        if !name_t.is_empty() {
            exact_name_buckets
                .entry(hash_str_ci(name_t))
                .or_default()
                .push(app_idx);
        }
        if let Some(g) = m.generic_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let gh = hash_str_ci(g);
            let slot = exact_name_buckets.entry(gh).or_default();
            if slot.last().copied() != Some(app_idx) {
                slot.push(app_idx);
            }
        }

        let mut add_str = |s: &str| {
            mask |= str_char_mask(s);
            let bytes = s.as_bytes();
            if bytes.is_empty() || bytes[0] >= 128 {
                return;
            }
            let b0 = bytes[0].to_ascii_lowercase();
            let word = (b0 >> 6) as usize;
            let bit = 1u64 << (b0 & 63);
            if (seen_b0[word] & bit) == 0 {
                seen_b0[word] |= bit;
                first_byte_buckets[b0 as usize].push(app_idx);
            }
            if bytes.len() == 1 {
                has_short_key = true;
            } else if bytes[1] < 128 {
                let p2 = prefix2_key(b0, bytes[1].to_ascii_lowercase());
                if !seen_p2.contains(&p2) {
                    seen_p2.push(p2);
                    prefix2_buckets.entry(p2).or_default().push(app_idx);
                }
            }
            let kh = hash_str_ci(s);
            let slot = exact_key_buckets.entry(kh).or_default();
            if slot.last().copied() != Some(app_idx) {
                slot.push(app_idx);
            }
        };

        add_str(name_t);
        if let Some(g) = m.generic_name.as_deref() {
            add_str(g.trim());
        }
        for k in &m.keys {
            add_str(k);
        }
        for k in &m.pinyin_initials {
            add_str(k);
        }
        crate::matcher_app::for_each_derived_key(m, &mut add_str);
        if has_short_key {
            short_key_apps.push(app_idx);
        }
        char_masks[idx] = mask;
    }

    AppSearchIndex {
        ptr: apps.as_ptr() as usize,
        len: apps.len(),
        fp,
        first_byte_buckets,
        prefix2_buckets,
        exact_name_buckets,
        exact_key_buckets,
        short_key_apps,
        char_masks,
    }
}

/// Borrow the thread-local [`AppSearchIndex`] using a caller-supplied
/// precomputed `fp` (avoiding a duplicate 500-app fingerprint scan).
pub(crate) fn with_index_fp<R>(
    apps: &[AppCandidateMeta],
    fp: u64,
    f: impl FnOnce(&AppSearchIndex) -> R,
) -> R {
    let ptr = apps.as_ptr() as usize;
    let len = apps.len();
    APP_INDEX.with(|cell| {
        let mut slot = cell.borrow_mut();
        let hit = slot
            .as_ref()
            .is_some_and(|idx| idx.ptr == ptr && idx.len == len && idx.fp == fp);
        if !hit {
            *slot = Some(build_index(apps, fp));
        }
        f(slot.as_ref().unwrap())
    })
}

/// Borrow the thread-local [`AppSearchIndex`] for `apps`, rebuilding it only
/// when the slice pointer, length, or content fingerprint changes.
pub(crate) fn with_index<R>(apps: &[AppCandidateMeta], f: impl FnOnce(&AppSearchIndex) -> R) -> R {
    let fp = apps_fingerprint(apps);
    with_index_fp(apps, fp, f)
}

impl AppSearchIndex {
    #[inline]
    pub(crate) fn exact_name_bucket(&self, token: &str) -> &[u16] {
        self.exact_name_buckets
            .get(&hash_str_ci(token))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn exact_key_bucket(&self, token: &str) -> &[u16] {
        self.exact_key_buckets
            .get(&hash_str_ci(token))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn prefix_bucket(&self, token_ascii_lower: &str) -> &[u16] {
        let bytes = token_ascii_lower.as_bytes();
        if bytes.len() >= 2 {
            self.prefix2_buckets
                .get(&prefix2_key(bytes[0], bytes[1]))
                .map(Vec::as_slice)
                .unwrap_or(&[])
        } else if bytes.len() == 1 {
            self.first_byte_buckets
                .get(bytes[0] as usize)
                .map(Vec::as_slice)
                .unwrap_or(&[])
        } else {
            &[]
        }
    }

    #[inline]
    pub(crate) fn short_key_apps(&self) -> &[u16] {
        &self.short_key_apps
    }

    #[inline]
    pub(crate) fn char_masks(&self) -> &[u64] {
        &self.char_masks
    }
}

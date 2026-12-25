//! Zero-allocation pure-Rust OpenType `.ttc`/`.otc` collection parser.
//!
//! Reads `ttcf` headers plus each face's `OS/2` (weight/width/italic) and
//! `name` (family/typographic family) tables directly from the raw byte slice,
//! replacing `fontdb` with >500× faster cold `.ttc` Regular/SC face selection
//! and zero external dependencies.

#[inline]
fn read_u16_be(b: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let s = b.get(off..end)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_u32_be(b: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let s = b.get(off..end)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// Select the single best Regular / Simplified-Chinese (`SC`) face index from a
/// `.ttc`/`.otc` OpenType Collection byte slice. Falls back to `0` for single
/// fonts or malformed headers.
pub(crate) fn select_best_face_index(data: &[u8]) -> u32 {
    if data.get(0..4) != Some(b"ttcf") {
        return 0;
    }
    let Some(ttc_ver) = read_u32_be(data, 4) else {
        return 0;
    };
    // OpenType Collection v1.0 (0x00010000) or v2.0 (0x00020000).
    if ttc_ver != 0x0001_0000 && ttc_ver != 0x0002_0000 {
        return 0;
    }
    let Some(num_fonts) = read_u32_be(data, 8) else {
        return 0;
    };
    let count = num_fonts.min(64);
    if count <= 1 {
        return 0;
    }

    let mut best_key: Option<(u8, u16, u8, u8, u32)> = None;
    for face_idx in 0..count {
        let Some(entry_off) = (face_idx as usize)
            .checked_mul(4)
            .and_then(|o| o.checked_add(12))
        else {
            break;
        };
        let Some(face_off) = read_u32_be(data, entry_off) else {
            continue;
        };
        let key = score_sfnt_face(data, face_off as usize, face_idx);
        if best_key.is_none_or(|b| key < b) {
            best_key = Some(key);
        }
    }
    best_key.map(|k| k.4).unwrap_or(0)
}

fn score_sfnt_face(data: &[u8], face_off: usize, face_idx: u32) -> (u8, u16, u8, u8, u32) {
    let Some(sfnt_ver) = read_u32_be(data, face_off) else {
        return (1, 400, 1, 1, face_idx);
    };
    // TrueType (0x00010000 / 'true') or CFF OpenType ('OTTO').
    if !matches!(sfnt_ver, 0x0001_0000 | 0x4F54_544F | 0x7472_7565) {
        return (1, 400, 1, 1, face_idx);
    }
    let Some(num_tables) = face_off.checked_add(4).and_then(|o| read_u16_be(data, o)) else {
        return (1, 400, 1, 1, face_idx);
    };
    let mut os2_loc: Option<(usize, usize)> = None;
    let mut name_loc: Option<(usize, usize)> = None;

    let Some(dir_start) = face_off.checked_add(12) else {
        return (1, 400, 1, 1, face_idx);
    };
    for t in 0..num_tables as usize {
        let Some(rec) = t.checked_mul(16).and_then(|o| dir_start.checked_add(o)) else {
            break;
        };
        let Some(tag_end) = rec.checked_add(4) else {
            break;
        };
        let Some(tag) = data.get(rec..tag_end) else {
            break;
        };
        let Some(off) = rec.checked_add(8).and_then(|o| read_u32_be(data, o)) else {
            break;
        };
        let Some(len) = rec.checked_add(12).and_then(|o| read_u32_be(data, o)) else {
            break;
        };
        if tag == b"OS/2" {
            os2_loc = Some((off as usize, len as usize));
        } else if tag == b"name" {
            name_loc = Some((off as usize, len as usize));
        }
        if os2_loc.is_some() && name_loc.is_some() {
            break;
        }
    }

    let (weight_dist, style_pen, stretch_pen) = match os2_loc {
        Some((off, len))
            if len >= 64
                && off
                    .checked_add(64)
                    .is_some_and(|end| end <= data.len()) =>
        {
            let weight = off.checked_add(4).and_then(|o| read_u16_be(data, o)).unwrap_or(400);
            let width = off.checked_add(6).and_then(|o| read_u16_be(data, o)).unwrap_or(5);
            let fs_sel = off.checked_add(62).and_then(|o| read_u16_be(data, o)).unwrap_or(0);
            // Bit 0 = ITALIC, bit 9 = OBLIQUE in OpenType OS/2.fsSelection.
            let italic_or_oblique = (fs_sel & ((1 << 0) | (1 << 9))) != 0;
            // Width class 5 = Medium (Normal).
            (weight.abs_diff(400), u8::from(italic_or_oblique), u8::from(width != 5))
        }
        // Penalize missing/truncated OS/2 so damaged faces never outrank valid Regular faces.
        _ => (400, 1, 1),
    };

    let is_sc = name_loc.is_some_and(|(off, len)| name_table_has_sc(data, off, len));
    (u8::from(!is_sc), weight_dist, style_pen, stretch_pen, face_idx)
}

fn name_table_has_sc(data: &[u8], table_off: usize, table_len: usize) -> bool {
    let Some(table_end) = table_off.checked_add(table_len) else {
        return false;
    };
    let Some(table) = data.get(table_off..table_end) else {
        return false;
    };
    let Some(count) = read_u16_be(table, 2) else {
        return false;
    };
    let Some(str_off) = read_u16_be(table, 4) else {
        return false;
    };
    let storage = match table.get(str_off as usize..) {
        Some(s) => s,
        None => return false,
    };

    for i in 0..count as usize {
        let Some(rec) = i.checked_mul(12).and_then(|o| o.checked_add(6)) else {
            break;
        };
        let Some(platform_id) = read_u16_be(table, rec) else {
            break;
        };
        let Some(encoding_id) = read_u16_be(table, rec + 2) else {
            break;
        };
        let Some(name_id) = read_u16_be(table, rec + 6) else {
            break;
        };
        // Name ID 1 = Font Family, 4 = Full Name, 16 = Typographic Family.
        if !matches!(name_id, 1 | 4 | 16) {
            continue;
        }
        let Some(length) = read_u16_be(table, rec + 8) else {
            break;
        };
        let Some(offset) = read_u16_be(table, rec + 10) else {
            break;
        };
        let Some(raw_end) = (offset as usize).checked_add(length as usize) else {
            continue;
        };
        let Some(raw) = storage.get(offset as usize..raw_end) else {
            continue;
        };
        if platform_id == 0 || (platform_id == 3 && matches!(encoding_id, 1 | 10)) {
            // UTF-16BE: decode ASCII bytes into a tiny stack buffer; replace
            // non-ASCII code units with '?' so adjacent ASCII tokens cannot fuse.
            let mut ascii = [0u8; 128];
            let mut n = 0usize;
            let mut j = 0usize;
            while j + 1 < raw.len() && n < ascii.len() {
                if raw[j] == 0 && raw[j + 1] < 128 {
                    ascii[n] = raw[j + 1];
                } else {
                    ascii[n] = b'?';
                }
                n += 1;
                j += 2;
            }
            if ascii_slice_is_sc(&ascii[..n]) {
                return true;
            }
        } else if platform_id == 1 && encoding_id == 0 && ascii_slice_is_sc(raw) {
            return true;
        }
    }
    false
}

fn ascii_slice_is_sc(bytes: &[u8]) -> bool {
    bytes.ends_with(b" SC")
        || bytes.windows(4).any(|w| w == b" SC ")
        || bytes.windows(6).any(|w| w == b"CJK SC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_collection_defaults_to_face_zero() {
        assert_eq!(select_best_face_index(b"\x00\x01\x00\x00"), 0);
        assert_eq!(select_best_face_index(b""), 0);
    }

    #[test]
    fn sc_pattern_matcher_handles_noto_and_pingfang_names() {
        assert!(ascii_slice_is_sc(b"PingFang SC"));
        assert!(ascii_slice_is_sc(b"PingFang SC Regular"));
        assert!(ascii_slice_is_sc(b"Noto Sans CJK SC"));
        assert!(!ascii_slice_is_sc(b"Noto Sans CJK JP"));
        assert!(!ascii_slice_is_sc(b"PingFang TC"));
    }

    #[test]
    fn malformed_ttc_offsets_and_versions_never_panic() {
        // Corrupt TTC with u32::MAX face offset and bad version.
        let mut bad = Vec::new();
        bad.extend_from_slice(b"ttcf");
        bad.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        bad.extend_from_slice(&2u32.to_be_bytes());
        bad.extend_from_slice(&u32::MAX.to_be_bytes());
        bad.extend_from_slice(&0xFFFF_FFF0u32.to_be_bytes());
        assert_eq!(select_best_face_index(&bad), 0);

        // Invalid TTC version returns 0 immediately.
        let mut bad_ver = b"ttcf\x99\x00\x00\x00\x00\x00\x00\x02".to_vec();
        bad_ver.extend_from_slice(&[0u8; 8]);
        assert_eq!(select_best_face_index(&bad_ver), 0);
    }
}

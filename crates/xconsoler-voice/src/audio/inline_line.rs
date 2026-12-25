//! Zero-init, zero-heap-alloc 256-byte inline UTF-8 line buffer with lazy heap
//! spill for [`super::sentence_split`].

use std::fmt;
use std::mem::MaybeUninit;

const SPILLED: u16 = u16::MAX;

/// Inline 256-byte UTF-8 buffer avoiding heap allocation and zero-init on 99.9% of lines.
/// `len == SPILLED` marks heap spill so hot push/read paths need only a single `u16` compare.
pub(super) struct InlineLine {
    buf: [MaybeUninit<u8>; 256],
    len: u16,
    spill: String,
}

impl Default for InlineLine {
    #[inline(always)]
    fn default() -> Self {
        InlineLine {
            buf: [MaybeUninit::uninit(); 256],
            len: 0,
            spill: String::new(),
        }
    }
}

impl Clone for InlineLine {
    fn clone(&self) -> Self {
        let mut out = InlineLine::default();
        if self.len == SPILLED {
            out.spill = self.spill.clone();
            out.len = SPILLED;
        } else if self.len > 0 {
            let n = usize::from(self.len);
            // SAFETY: `0..n` bytes of `self.buf` are initialized valid UTF-8.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.buf.as_ptr().cast::<u8>(),
                    out.buf.as_mut_ptr().cast::<u8>(),
                    n,
                );
            }
            out.len = self.len;
        }
        out
    }
}

impl fmt::Debug for InlineLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("InlineLine").field(&inline_as_str(self)).finish()
    }
}

#[inline(always)]
pub(super) fn inline_as_str(line: &InlineLine) -> &str {
    if line.len == SPILLED {
        return line.spill.as_str();
    }
    let n = usize::from(line.len);
    // SAFETY: `0..n` bytes were initialized from valid UTF-8 slices.
    unsafe {
        let slice = std::slice::from_raw_parts(line.buf.as_ptr().cast::<u8>(), n);
        std::str::from_utf8_unchecked(slice)
    }
}

#[inline(always)]
pub(super) fn inline_len(line: &InlineLine) -> usize {
    if line.len == SPILLED {
        line.spill.len()
    } else {
        usize::from(line.len)
    }
}

#[inline(always)]
pub(super) fn inline_is_empty(line: &InlineLine) -> bool {
    line.len == 0
}

#[inline(always)]
pub(super) fn inline_clear(line: &mut InlineLine) {
    if line.len == SPILLED {
        line.spill.clear();
    }
    line.len = 0;
}

#[cold]
#[inline(never)]
pub(super) fn inline_push_spill(line: &mut InlineLine, bytes: &[u8]) {
    if line.len != SPILLED {
        let n = usize::from(line.len);
        line.spill.clear();
        line.spill.reserve(n + bytes.len() + 64);
        // SAFETY: `0..n` bytes are initialized valid UTF-8, `bytes` is valid UTF-8.
        unsafe {
            let v = line.spill.as_mut_vec();
            let src = std::slice::from_raw_parts(line.buf.as_ptr().cast::<u8>(), n);
            v.extend_from_slice(src);
            v.extend_from_slice(bytes);
        }
        line.len = SPILLED;
    } else {
        // SAFETY: `bytes` is valid UTF-8.
        unsafe {
            line.spill.as_mut_vec().extend_from_slice(bytes);
        }
    }
}

#[inline(always)]
pub(super) fn inline_push_byte1(line: &mut InlineLine, b: u8) {
    let n = line.len;
    if n < 256 {
        line.buf[usize::from(n)].write(b);
        line.len = n + 1;
    } else {
        inline_push_spill(line, &[b]);
    }
}

#[inline(always)]
pub(super) fn inline_push_bytes3(line: &mut InlineLine, bytes: &[u8]) {
    let n = line.len;
    if n <= 253 {
        // SAFETY: `n + 3 <= 256` and `bytes.len() >= 3`.
        unsafe {
            let p = line.buf.as_mut_ptr().cast::<u8>().add(usize::from(n));
            *p = bytes[0];
            *p.add(1) = bytes[1];
            *p.add(2) = bytes[2];
        }
        line.len = n + 3;
    } else {
        inline_push_spill(line, bytes);
    }
}

#[inline]
pub(super) fn inline_push_str(line: &mut InlineLine, s: &str) {
    let bytes = s.as_bytes();
    let n = usize::from(line.len);
    if line.len != SPILLED && n + bytes.len() <= 256 {
        // SAFETY: `n + bytes.len() <= 256`, non-overlapping.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                line.buf.as_mut_ptr().cast::<u8>().add(n),
                bytes.len(),
            );
        }
        line.len = (n + bytes.len()) as u16;
    } else {
        inline_push_spill(line, bytes);
    }
}

pub(super) fn inline_drain_prefix(line: &mut InlineLine, count: usize) {
    if line.len == SPILLED {
        line.spill.drain(..count);
        if line.spill.is_empty() {
            line.len = 0;
        }
    } else {
        let n = usize::from(line.len);
        let rem = n.saturating_sub(count);
        if rem > 0 && count > 0 {
            // SAFETY: `count + rem == n <= 256`, valid within `line.buf`.
            unsafe {
                let p = line.buf.as_mut_ptr().cast::<u8>();
                std::ptr::copy(p.add(count), p, rem);
            }
        }
        line.len = rem as u16;
    }
}

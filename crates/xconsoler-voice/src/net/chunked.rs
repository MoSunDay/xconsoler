//! Stateful O(N) incremental HTTP/1.1 `Transfer-Encoding: chunked` decoder.
//!
//! Each wire byte is scanned once and payload slices are copied directly into
//! the caller's output buffer with zero quadratic re-parsing across socket reads.

const MAX_SIZE_LINE_BYTES: usize = 1024;
const MAX_TRAILER_BYTES: usize = 64 * 1024;
const MAX_EAGER_ALLOC: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    SizeLine,
    Data { remaining: usize },
    DataCr,
    DataLf,
    TrailerStart,
    TrailerStartLf,
    TrailerLine,
    TrailerLineLf,
    Done,
}

/// Incremental chunked transfer decoder.
#[derive(Debug, Clone)]
pub struct ChunkedDecoder {
    phase: Phase,
    line_buf: Vec<u8>,
    trailer_bytes: usize,
}

/// Constructs a fresh incremental [`ChunkedDecoder`].
pub fn new_chunked_decoder() -> ChunkedDecoder {
    ChunkedDecoder {
        phase: Phase::SizeLine,
        line_buf: Vec::with_capacity(32),
        trailer_bytes: 0,
    }
}

/// True once the terminating `0\r\n` chunk and final CRLF trailer terminator
/// have been consumed.
pub fn is_done(dec: &ChunkedDecoder) -> bool {
    dec.phase == Phase::Done
}

/// Feeds `input` bytes into `dec`, appending decoded payload bytes to `out`
/// while enforcing `max_bytes`. Returns `Ok((done, consumed_bytes))` where
/// `consumed_bytes` is the exact prefix of `input` consumed before reaching
/// `Done` (allowing keep-alive callers to detect unexpected trailing bytes).
pub fn feed_chunked_counted(
    dec: &mut ChunkedDecoder,
    input: &[u8],
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<(bool, usize), String> {
    let mut i = 0usize;
    while i < input.len() {
        match dec.phase {
            Phase::Done => return Ok((true, i)),
            Phase::SizeLine => {
                // Fast inline hex chunk-size parser when `line_buf` is empty and a
                // clean `<hex>\r\n` size line sits contiguously in `input[i..]`.
                if dec.line_buf.is_empty() {
                    let mut j = i;
                    let mut val = 0usize;
                    let mut digits = 0usize;
                    let mut overflow = false;
                    while j < input.len() {
                        let d = match input[j] {
                            b'0'..=b'9' => (input[j] - b'0') as usize,
                            b'a'..=b'f' => (input[j] - b'a' + 10) as usize,
                            b'A'..=b'F' => (input[j] - b'A' + 10) as usize,
                            _ => break,
                        };
                        match val.checked_mul(16).and_then(|v| v.checked_add(d)) {
                            Some(nv) => val = nv,
                            None => {
                                overflow = true;
                                break;
                            }
                        }
                        digits += 1;
                        j += 1;
                    }
                    if !overflow
                        && digits > 0
                        && j + 1 < input.len()
                        && input[j] == b'\r'
                        && input[j + 1] == b'\n'
                    {
                        i = j + 2;
                        if val == 0 {
                            dec.phase = Phase::TrailerStart;
                        } else {
                            if out.len().saturating_add(val) > max_bytes {
                                return Err("http recv: chunked body exceeded cap".to_string());
                            }
                            let want = val.min(MAX_EAGER_ALLOC);
                            if out.capacity() - out.len() < want {
                                out.reserve(want);
                            }
                            dec.phase = Phase::Data { remaining: val };
                        }
                        continue;
                    }
                }
                let b = input[i];
                i += 1;
                if b == b'\n' {
                    if dec.line_buf.last() != Some(&b'\r') {
                        return Err("http recv: chunk size line missing CR".to_string());
                    }
                    dec.line_buf.pop();
                    let size = parse_chunk_size(&dec.line_buf)?;
                    dec.line_buf.clear();
                    if size == 0 {
                        dec.phase = Phase::TrailerStart;
                    } else {
                        if out.len().saturating_add(size) > max_bytes {
                            return Err("http recv: chunked body exceeded cap".to_string());
                        }
                        let want = size.min(MAX_EAGER_ALLOC);
                        if out.capacity() - out.len() < want {
                            out.reserve(want);
                        }
                        dec.phase = Phase::Data { remaining: size };
                    }
                } else {
                    if dec.line_buf.len() >= MAX_SIZE_LINE_BYTES {
                        return Err("http recv: chunk size line too long".to_string());
                    }
                    dec.line_buf.push(b);
                }
            }
            Phase::Data { remaining } => {
                let avail = input.len() - i;
                let take = avail.min(remaining);
                if out.len().saturating_add(take) > max_bytes {
                    return Err("http recv: chunked body exceeded cap".to_string());
                }
                out.extend_from_slice(&input[i..i + take]);
                i += take;
                let left = remaining - take;
                if left == 0 {
                    if i + 1 < input.len() && input[i] == b'\r' && input[i + 1] == b'\n' {
                        i += 2;
                        dec.phase = Phase::SizeLine;
                    } else {
                        dec.phase = Phase::DataCr;
                    }
                } else {
                    dec.phase = Phase::Data { remaining: left };
                }
            }
            Phase::DataCr => {
                if input[i] != b'\r' {
                    return Err("http recv: chunk missing trailing CR".to_string());
                }
                i += 1;
                dec.phase = Phase::DataLf;
            }
            Phase::DataLf => {
                if input[i] != b'\n' {
                    return Err("http recv: chunk missing trailing LF".to_string());
                }
                i += 1;
                dec.phase = Phase::SizeLine;
            }
            Phase::TrailerStart => {
                let b = input[i];
                i += 1;
                dec.trailer_bytes = dec.trailer_bytes.saturating_add(1);
                if dec.trailer_bytes > MAX_TRAILER_BYTES {
                    return Err("http recv: chunked trailers exceeded cap".to_string());
                }
                if b == b'\r' {
                    dec.phase = Phase::TrailerStartLf;
                } else if b == b'\n' {
                    return Err("http recv: chunked trailer missing CR".to_string());
                } else {
                    dec.phase = Phase::TrailerLine;
                }
            }
            Phase::TrailerStartLf => {
                if input[i] != b'\n' {
                    return Err("http recv: chunked trailer missing LF".to_string());
                }
                i += 1;
                dec.phase = Phase::Done;
                return Ok((true, i));
            }
            Phase::TrailerLine => {
                let b = input[i];
                i += 1;
                dec.trailer_bytes = dec.trailer_bytes.saturating_add(1);
                if dec.trailer_bytes > MAX_TRAILER_BYTES {
                    return Err("http recv: chunked trailers exceeded cap".to_string());
                }
                if b == b'\r' {
                    dec.phase = Phase::TrailerLineLf;
                } else if b == b'\n' {
                    return Err("http recv: chunked trailer line missing CR".to_string());
                }
            }
            Phase::TrailerLineLf => {
                if input[i] != b'\n' {
                    return Err("http recv: chunked trailer line missing LF".to_string());
                }
                i += 1;
                dec.phase = Phase::TrailerStart;
            }
        }
    }
    Ok((dec.phase == Phase::Done, i))
}

/// Feeds `input` bytes into `dec`, returning `Ok(true)` once complete.
pub fn feed_chunked(
    dec: &mut ChunkedDecoder,
    input: &[u8],
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<bool, String> {
    feed_chunked_counted(dec, input, out, max_bytes).map(|(done, _)| done)
}

fn parse_chunk_size(line: &[u8]) -> Result<usize, String> {
    let text = std::str::from_utf8(line)
        .map_err(|_| "http recv: bad chunk size".to_string())?
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("http recv: bad chunk size {text:?}"));
    }
    usize::from_str_radix(text, 16).map_err(|_| format!("http recv: bad chunk size {text:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_decoder_handles_arbitrary_splits_extensions_and_trailers() {
        let wire = b"4;ext=1\r\nRust\r\n6\r\nVoice!\r\n0\r\nX-Checksum: ok\r\n\r\nEXTRA";
        for step in [1usize, 2, 3, 7, 64] {
            let mut dec = new_chunked_decoder();
            let mut out = Vec::new();
            let mut done = false;
            let mut total_consumed = 0usize;
            for piece in wire.chunks(step) {
                let (d, used) = feed_chunked_counted(&mut dec, piece, &mut out, 1024).expect("feed");
                total_consumed += used;
                if d {
                    done = true;
                    break;
                }
            }
            assert!(done && is_done(&dec));
            assert_eq!(out, b"RustVoice!");
            assert_eq!(total_consumed, wire.len() - b"EXTRA".len());
        }
        let mut dec = new_chunked_decoder();
        let mut out = Vec::new();
        assert!(feed_chunked(&mut dec, b"2\r\nokXX", &mut out, 1024).is_err());

        // Reject signed hex prefix `+2` and bare LF trailers.
        let mut dec2 = new_chunked_decoder();
        assert!(feed_chunked(&mut dec2, b"+2\r\nok\r\n0\r\n\r\n", &mut out, 1024).is_err());
        let mut dec3 = new_chunked_decoder();
        assert!(feed_chunked(&mut dec3, b"0\r\nX-Bad: 1\n\r\n", &mut out, 1024).is_err());
    }
}

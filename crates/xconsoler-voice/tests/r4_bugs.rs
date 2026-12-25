//! Round-4 regression tests for `xconsoler-voice` bug fixes (`18-1`).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use xconsoler_voice::audio::sentence_split::{
    flush, new_splitter, push_delta, sanitize_for_speech,
};
use xconsoler_voice::config::lexicon::{parse_lexicon_tsv, postprocess_transcript};
use xconsoler_voice::net::chunked::{feed_chunked_counted, new_chunked_decoder};
use xconsoler_voice::net::http::{parse_url, Post};
use xconsoler_voice::net::http_raw::post_raw_until;
use xconsoler_voice::opencoder::parse::strip_ansi;

#[test]
fn v4_strip_ansi_preserves_utf8_after_malformed_escape() {
    assert_eq!(strip_ansi("\x1b测试"), "测试");
    assert_eq!(strip_ansi("\x1b[38;5测试文本"), "测试文本");
    assert_eq!(strip_ansi("前缀\x1b[31m高亮\x1b[0m后缀"), "前缀高亮后缀");
}

#[test]
fn v8_chunked_decoder_caps_eager_reserve_on_forged_size() {
    let mut dec = new_chunked_decoder();
    let mut out = Vec::new();
    // Server announces a 15 MiB chunk then sends only 4 bytes before closing.
    let (done, _) =
        feed_chunked_counted(&mut dec, b"F00000\r\nabcd", &mut out, 16 * 1024 * 1024).unwrap();
    assert!(!done);
    assert_eq!(out, b"abcd");
    // Must not have eagerly pre-allocated anywhere near 15 MiB.
    assert!(
        out.capacity() <= 512 * 1024,
        "eager reserve too large: {}",
        out.capacity()
    );
}

#[test]
fn v3_http_raw_connect_and_exchange_succeeds_over_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    let srv = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0u8; 512];
            let _ = stream.read(&mut req_buf);
            let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 4\r\nConnection: close\r\n\r\nTEST";
            let _ = stream.write_all(resp);
        }
    });
    let url = parse_url(&format!("http://{addr}/v1/test")).unwrap();
    let post = Post {
        url,
        content_type: "application/json".to_string(),
        headers: Vec::new(),
        body: b"{}".to_vec(),
        timeout_ms: 3_000,
    };
    let resp = post_raw_until(&post, &mut || false).expect("loopback post");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"TEST");
    let _ = srv.join();
}

#[test]
fn v10_postprocess_transcript_handles_stack_overflow_and_unchanged_cleanly() {
    // Traditional Chinese string within 384 bytes that expands or converts accurately.
    let lex = parse_lexicon_tsv("OpenCoder\t\t開放編碼器\tvoice_asr\t100\t1\n");
    let trad = "請使用開放編碼器來檢查軟件與計算機網絡狀態。";
    let res = postprocess_transcript(true, Some(&lex), trad);
    assert!(res.contains("OpenCoder"), "lexicon rule applied: {res}");
    assert!(res.contains("软件"), "t2s applied: {res}");
    // Pure simplified utterance hits Unchanged fast path and still applies lexicon.
    let simp = "请打开开放编码器。";
    let res2 = postprocess_transcript(true, Some(&lex), simp);
    assert!(res2.contains("OpenCoder"), "lexicon rule on unchanged: {res2}");
}

#[test]
fn v11_sentence_splitter_handles_ideographic_space_and_vt_ff_whitespace() {
    // Leading ideographic space `\u{3000}` before code fence must still suppress code block.
    let mut sp = new_splitter();
    let mut all = Vec::new();
    for ch in "\u{3000}```rust\nlet x = 1;\n```\n完成。".chars() {
        let mut s = [0u8; 4];
        all.extend(push_delta(&mut sp, ch.encode_utf8(&mut s)));
    }
    if let Some(tail) = flush(&mut sp) {
        all.push(tail);
    }
    assert_eq!(all, vec!["完成。"]);

    // Vertical tab (0x0B) and form feed (0x0C) must be normalized as single spaces.
    assert_eq!(sanitize_for_speech("hello\x0bworld\x0cok"), "hello world ok");

    // InlineLine > 256-byte spill path preserves full UTF-8 content accurately.
    let mut sp2 = new_splitter();
    let long_line = format!("{}。", "测试长行溢出".repeat(30)); // 543 bytes > 256B inline
    let mut out = Vec::new();
    for ch in long_line.chars() {
        let mut b = [0u8; 4];
        out.extend(push_delta(&mut sp2, ch.encode_utf8(&mut b)));
    }
    if let Some(t) = flush(&mut sp2) {
        out.push(t);
    }
    let joined: String = out.concat();
    assert!(joined.contains("测试长行溢出"), "spilled line lost: {joined}");
    assert!(joined.ends_with('。'));
}

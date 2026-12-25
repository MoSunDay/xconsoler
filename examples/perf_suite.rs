//! Offline deterministic release-mode micro-benchmark suite covering all 7
//! performance pillars of `xconsoler`.

use std::env;
use std::fs;
use std::hint::black_box;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Instant;

use xconsoler_core::alias::AliasDef;
use xconsoler_core::hooks::{build_app_meta, AppCandidateMeta};
use xconsoler_core::input::{key_press, KeyCode, KeyMods};
use xconsoler_core::matcher::ranked_candidates_with_apps;
use xconsoler_core::platform::Platform;
use xconsoler_core::settings;
use xconsoler_core::state;
use xconsoler_core::storage::{HistoryEntry, Store};
use xconsoler_cui::voice::{
    new_voice_render_cache, render_voice_card_cached, AudioEnergy, SiriPhase, VoiceBlock,
    VoiceCardModel, VoiceChipAction, VoiceFrameInput, VoiceThemeMode,
};
use xconsoler_cui::{
    build_scene, default_view_state, diff_scene_damage, discover_font_paths, glass_dark,
    load_system_fonts, rasterize_scene, rasterize_scene_regions, system_font_dirs,
};
use xconsoler_voice::audio::aec::{new_aec, process_frame, AecConfig};
use xconsoler_voice::audio::echo_ref::{new_echo_ref, push_echo_ref_pcm, set_echo_active};
use xconsoler_voice::audio::sentence_split::{flush, new_splitter, push_delta};
use xconsoler_voice::config::lexicon::{parse_lexicon_tsv, postprocess_transcript};
use xconsoler_voice::net::http::{parse_url, Post};
use xconsoler_voice::net::http_raw::post_raw_until;

struct BenchResult {
    name: &'static str,
    unit: &'static str,
    iters: usize,
    avg_us: f64,
    ops_per_sec: f64,
}

fn measure<F: FnMut()>(
    name: &'static str,
    unit: &'static str,
    warmup: usize,
    iters: usize,
    mut f: F,
) -> BenchResult {
    for _ in 0..warmup {
        f();
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        f();
    }
    let avg_us = (t0.elapsed().as_secs_f64() * 1_000_000.0) / iters as f64;
    let ops_per_sec = if avg_us > 0.0 { 1_000_000.0 / avg_us } else { 0.0 };
    BenchResult { name, unit, iters, avg_us, ops_per_sec }
}

fn make_synthetic_apps(n: usize) -> Vec<AppCandidateMeta> {
    let cjk = [
        "微信", "网易云音乐", "飞书文档", "钉钉办公", "百度网盘",
        "金山文档", "哔哩哔哩", "腾讯会议", "剪映专业版", "系统设置",
    ];
    let ascii = [
        "Firefox Web Browser", "Visual Studio Code", "Alacritty Terminal",
        "Obsidian Notes", "GIMP Image Editor", "VLC Media Player",
        "LibreOffice Writer", "Thunderbird Mail", "Blender 3D", "Inkscape Vector",
    ];
    (0..n)
        .map(|i| {
            let is_cjk = i % 5 == 0;
            let name = if is_cjk {
                format!("{} {}", cjk[i % cjk.len()], i)
            } else {
                format!("{} {}", ascii[i % ascii.len()], i)
            };
            let generic = if is_cjk { "网络通信办公" } else { "Productivity Utility" };
            build_app_meta(
                format!("org.example.app{i}"),
                name,
                Some(generic.to_string()),
                Some(format!("/usr/bin/app{i} --flag")),
                None,
                "bench".to_string(),
                vec!["editor".into(), "network".into(), "工具".into()],
                false,
            )
        })
        .collect()
}

fn make_synthetic_store() -> Store {
    let mut store = Store::default();
    if let Some(br) = store.aliases.iter_mut().find(|a| a.name == "br") {
        for i in 0..300 {
            br.shortcuts.insert(
                format!("site-{i:03}-docs"),
                format!("https://docs.example.org/section/{i}"),
            );
        }
    }
    for i in 0..100u64 {
        store.history.push(HistoryEntry::new(
            "br",
            &format!("site-{:03}-docs", i % 60),
            1_700_000_000 + i,
        ));
    }
    store.aliases.push(AliasDef {
        name: "note".to_string(),
        triggers: vec!["n".to_string()],
        linux: Some("echo {input}".to_string()),
        macos: Some("echo {input}".to_string()),
        shortcuts: Default::default(),
    });
    store
}

fn bench_pinyin_and_keys() -> BenchResult {
    measure("core_pinyin_and_app_meta_500", "500 apps", 1, 10, || {
        black_box(make_synthetic_apps(500).len());
    })
}

fn bench_ranking_keystroke() -> BenchResult {
    let store = make_synthetic_store();
    let apps = make_synthetic_apps(500);
    let mut app = state::new(store.clone(), false);
    app.apps = apps.clone();
    measure("core_ranking_keystroke_cycle", "key+nav", 20, 400, || {
        app.input = "br site-01".to_string();
        black_box(state::candidates(&app));
        black_box(state::selected(&app));
        black_box(state::ghost_completion(&app));
        app.cursor = 1;
        black_box(state::candidates(&app));
        black_box(state::selected(&app));
        app.input = "app wx".to_string();
        app.cursor = 0;
        black_box(ranked_candidates_with_apps(
            &store,
            &store.aliases,
            &apps,
            "app wx",
            5,
        ));
    })
}

fn bench_settings_keystroke() -> BenchResult {
    let store = make_synthetic_store();
    let mut st = settings::new_for(Platform::Linux);
    let down = key_press(KeyCode::Down, KeyMods::NONE);
    let up = key_press(KeyCode::Up, KeyMods::NONE);
    measure("core_settings_nav_keystroke", "2 keys", 20, 1000, || {
        let (s1, _, _) = settings::handle_key_ref(&st, &store, down);
        let (s2, _, _) = settings::handle_key_ref(&s1, &store, up);
        st = s2;
        black_box(st.cursor);
    })
}

fn bench_cui_raster_interactive() -> BenchResult {
    let fonts = load_system_fonts();
    let theme = glass_dark(88, false);
    let store = make_synthetic_store();
    let mut app = state::new(store, false);
    app.apps = make_synthetic_apps(50);
    app.input = "br site-01".to_string();
    let mut view_a = default_view_state(720, 420);
    view_a.caret_visible = true;
    let mut view_b = default_view_state(720, 420);
    view_b.caret_visible = false;
    let scene_a = build_scene(&app, &view_a, &fonts, &theme);
    let scene_b = build_scene(&app, &view_b, &fonts, &theme);
    let scale = 2u32;
    let mut buf = vec![0u8; (scene_a.logical_w * scale * scene_a.logical_h * scale * 4) as usize];
    rasterize_scene(&scene_a, &fonts, scale, &mut buf);
    let mut prev = &scene_a;
    let mut toggle = false;
    measure("cui_raster_caret_blink_2x", "frame", 5, 120, || {
        toggle = !toggle;
        let next = if toggle { &scene_b } else { &scene_a };
        match diff_scene_damage(prev, next) {
            Some(rects) => {
                rasterize_scene_regions(next, &fonts, scale, &mut buf, &rects);
            }
            None => {
                rasterize_scene(next, &fonts, scale, &mut buf);
            }
        }
        prev = next;
        black_box(buf[0]);
    })
}

fn bench_cui_voice_frame() -> BenchResult {
    let fonts = load_system_fonts();
    let mut cache = new_voice_render_cache();
    let model = VoiceCardModel {
        phase: SiriPhase::OcListening,
        badge: "听写中".to_string(),
        hints: vec![
            ("Enter 发送".into(), VoiceChipAction::Flush),
            ("Esc 取消".into(), VoiceChipAction::Cancel),
            ("Ctrl+K 退出".into(), VoiceChipAction::Exit),
        ],
        blocks: vec![
            VoiceBlock {
                label: "听写".into(),
                body: "帮我检查一下当前仓库的性能瓶颈并优化到二十倍以上".into(),
                max_lines: 3, keep_tail: true, primary: true,
            },
            VoiceBlock {
                label: "状态".into(),
                body: "正在分析热点函数并生成基准报告".into(),
                max_lines: 2, keep_tail: false, primary: false,
            },
        ],
        siri_orb: true, is_error: false,
    };
    let energy = AudioEnergy { rms: 0.48, peak: 0.72, bands: [0.35, 0.58, 0.44, 0.29], voiced: true, is_tts: false };
    let mut t = 0.0f32;
    measure("cui_voice_siri_frame_2x", "frame", 5, 60, || {
        t += 0.0166;
        let input = VoiceFrameInput {
            theme: VoiceThemeMode::Dark, opacity: 0.88, scale: 2.0, time_sec: t, energy,
            fade_alpha: 1.0, palette_override: None, hovered_action: VoiceChipAction::None, blur_flush: false,
        };
        let (_, canvas) = render_voice_card_cached(&mut cache, &model, &fonts, &input);
        black_box(canvas.pixels.first().copied());
    })
}

fn bench_cui_font_discover() -> BenchResult {
    let dirs = system_font_dirs();
    measure("cui_font_discover", "scan", 2, 20, || {
        let (mono, ui) = discover_font_paths(&dirs);
        black_box((mono.len(), ui.len()));
    })
}

fn bench_voice_http_chunked() -> BenchResult {
    let chunk_size = 8192usize;
    let num_chunks = 512usize; // 4 MiB
    let mut wire = Vec::with_capacity(num_chunks * (chunk_size + 16) + 128);
    wire.extend_from_slice(
        b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    let payload_chunk = vec![0x5Au8; chunk_size];
    let size_hdr = format!("{chunk_size:x}\r\n");
    for _ in 0..num_chunks {
        wire.extend_from_slice(size_hdr.as_bytes());
        wire.extend_from_slice(&payload_chunk);
        wire.extend_from_slice(b"\r\n");
    }
    wire.extend_from_slice(b"0\r\n\r\n");
    let wire = std::sync::Arc::new(wire);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let iters = 3usize;
    let wire_srv = wire.clone();
    let srv = thread::spawn(move || {
        for _ in 0..(iters + 1) {
            if let Ok((mut s, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = s.read(&mut req_buf);
                for piece in wire_srv.chunks(8192) {
                    if s.write_all(piece).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let url = parse_url(&format!("http://127.0.0.1:{port}/v1/audio/speech")).unwrap();
    let post = Post {
        url,
        content_type: "application/json".to_string(),
        headers: vec![],
        body: b"{}".to_vec(),
        timeout_ms: 30_000,
    };
    let res = measure("voice_http_chunked_4mib", "4 MiB", 1, iters, || {
        let mut stop = || false;
        let resp = post_raw_until(&post, &mut stop).expect("chunked post");
        assert_eq!(resp.body.len(), chunk_size * num_chunks);
        black_box(resp.body[0]);
    });
    let _ = srv.join();
    res
}

fn bench_voice_aec_frame() -> BenchResult {
    let mut aec = new_aec(AecConfig::default());
    let echo_ref = new_echo_ref(16_000);
    set_echo_active(&echo_ref, true);
    let mut far_pcm = Vec::with_capacity(6400);
    for i in 0..3200 {
        let v = (((i as f32 * 0.13).sin() + (i as f32 * 0.041).cos()) * 6000.0) as i16;
        far_pcm.extend_from_slice(&v.to_le_bytes());
    }
    push_echo_ref_pcm(&echo_ref, &far_pcm);
    let mut mic_pcm = Vec::with_capacity(640);
    for i in 0..320 {
        let src = 3200 - 320 - 400 + i;
        let v = (((src as f32 * 0.13).sin() + (src as f32 * 0.041).cos()) * 3200.0) as i16;
        mic_pcm.extend_from_slice(&v.to_le_bytes());
    }
    for _ in 0..5 {
        let _ = process_frame(&mut aec, &mic_pcm, &echo_ref);
    }
    measure("voice_aec_20ms_frame_locked", "20ms frame", 5, 200, || {
        let out = process_frame(&mut aec, &mic_pcm, &echo_ref);
        black_box(out.residual_rms);
    })
}

fn bench_voice_sentence_split() -> BenchResult {
    let text = "这是一段用来测试增量分句器在长行流式输出场景下性能表现的中文文本，包含一些英文 identifier_name 和数字 3.14159，同时模拟长达两百多字符持续流式到达时的逐字扫描开销。第二句话紧接着到来，测试完整句子切分速度！";
    let chunks: Vec<&str> = text
        .char_indices()
        .map(|(i, c)| &text[i..i + c.len_utf8()])
        .collect();
    measure("voice_sentence_split_stream", "paragraph", 10, 500, || {
        let mut sp = new_splitter();
        let mut count = 0usize;
        for ch in &chunks {
            count += push_delta(&mut sp, ch).len();
        }
        if flush(&mut sp).is_some() {
            count += 1;
        }
        black_box(count);
    })
}

fn bench_voice_t2s_lexicon() -> BenchResult {
    let mut tsv = String::new();
    for i in 0..120 {
        tsv.push_str(&format!(
            "Term{i}\t\talias_a_{i},alias_b_{i},別名{i}\tvoice_asr\t100\t0\t\n"
        ));
    }
    let lex = parse_lexicon_tsv(&tsv);
    let sample = "Please check OpenCoder and git status in /home/m/xconsoler-src, 然後運行 cargo test 檢查 alias_a_42 與 繁體中文轉換 速度。";
    measure("voice_t2s_and_lexicon", "utterance", 20, 2000, || {
        let out = postprocess_transcript(true, Some(&lex), sample);
        black_box(out.len());
    })
}

fn main() {
    let json_path = env::args()
        .collect::<Vec<_>>()
        .windows(2)
        .find(|w| w[0] == "--json")
        .map(|w| w[1].clone());

    let results = vec![
        bench_pinyin_and_keys(),
        bench_ranking_keystroke(),
        bench_settings_keystroke(),
        bench_cui_raster_interactive(),
        bench_cui_voice_frame(),
        bench_cui_font_discover(),
        bench_voice_http_chunked(),
        bench_voice_aec_frame(),
        bench_voice_sentence_split(),
        bench_voice_t2s_lexicon(),
    ];

    println!("{:<32} {:>12} {:>14} {:>12}", "Benchmark", "Unit", "Avg (us)", "Ops/sec");
    println!("{}", "-".repeat(74));
    for r in &results {
        println!("{:<32} {:>12} {:>14.2} {:>12.1}", r.name, r.unit, r.avg_us, r.ops_per_sec);
    }

    if let Some(path) = json_path {
        let mut json = String::from("{\n  \"benchmarks\": [\n");
        for (i, r) in results.iter().enumerate() {
            let comma = if i + 1 < results.len() { "," } else { "" };
            json.push_str(&format!(
                "    {{\"name\":\"{}\",\"unit\":\"{}\",\"iters\":{},\"avg_us\":{:.3},\"ops_per_sec\":{:.3}}}{}\n",
                r.name, r.unit, r.iters, r.avg_us, r.ops_per_sec, comma
            ));
        }
        json.push_str("  ]\n}\n");
        fs::write(&path, json).expect("write json");
    }
}

//! Pure OpenCoder view-model constructor mapping runtime phase/text state
//! into a Siri Liquid Glass [`super::layout::VoiceCardModel`].

use super::layout::{VoiceBlock, VoiceCardModel, VoiceChipAction};
use super::palette::SiriPhase;

/// Decoupled OpenCoder snapshot data used to build a [`VoiceCardModel`].
#[derive(Debug, Clone, Copy)]
pub struct OpencoderViewData<'a> {
    pub phase_code: u32,
    pub session_open: bool,
    pub speaking: bool,
    pub duplex: bool,
    pub tts_playing: bool,
    pub turn_count: u32,
    pub queued_count: u32,
    pub live_transcript: &'a str,
    pub command: &'a str,
    pub tts_text: &'a str,
    pub output: &'a str,
    pub last_error: &'a str,
}

/// Builds a [`VoiceCardModel`] from live OpenCoder runtime state codes
/// (`1=Listening, 2=Transcribing, 3=Running, 4=Error, 5=Speaking`).
pub fn build_opencoder_card_model(data: &OpencoderViewData<'_>) -> VoiceCardModel {
    let hk = "Ctrl+K";
    let (phase, badge, hints, is_error) = match data.phase_code {
        1 if data.speaking => (
            SiriPhase::OcSpeaking,
            "OpenCoder · 说话中".to_string(),
            vec![
                ("Enter 立即发送".into(), VoiceChipAction::Flush),
                ("Esc 中断".into(), VoiceChipAction::Cancel),
                (format!("{hk} 退出"), VoiceChipAction::Exit),
            ],
            false,
        ),
        1 => {
            let tag = if data.duplex {
                "全双工监听"
            } else {
                "监听中"
            };
            let badge = if data.turn_count > 0 {
                format!("OpenCoder #{} · {tag}", data.turn_count)
            } else {
                format!("OpenCoder · {tag}")
            };
            let lead = if data.duplex {
                "说话自动对话"
            } else {
                "说话自动执行"
            };
            (
                SiriPhase::OcListening,
                badge,
                vec![
                    (lead.into(), VoiceChipAction::None),
                    (format!("{hk} 退出"), VoiceChipAction::Exit),
                ],
                false,
            )
        }
        5 if data.speaking => (
            SiriPhase::OcBargeIn,
            "OpenCoder · 打断听写中".to_string(),
            vec![
                ("Enter 立即发送".into(), VoiceChipAction::Flush),
                ("Esc 中断".into(), VoiceChipAction::Cancel),
                (format!("{hk} 退出"), VoiceChipAction::Exit),
            ],
            false,
        ),
        5 => (
            SiriPhase::OcTts,
            "OpenCoder · 播报中(全双工)".to_string(),
            vec![
                ("说话即打断".into(), VoiceChipAction::None),
                ("Esc 静音".into(), VoiceChipAction::Cancel),
                (format!("{hk} 退出"), VoiceChipAction::Exit),
            ],
            false,
        ),
        2 => (
            SiriPhase::OcThinking,
            "OpenCoder · 识别中…".to_string(),
            vec![
                ("Esc 中断".into(), VoiceChipAction::Cancel),
                (format!("{hk} 退出"), VoiceChipAction::Exit),
            ],
            false,
        ),
        3 => {
            let badge = if data.tts_playing {
                "OpenCoder · 执行/播报中…".to_string()
            } else if data.queued_count > 0 {
                format!("OpenCoder · 执行中(+{})…", data.queued_count)
            } else {
                "OpenCoder · 执行中…".to_string()
            };
            let mut h = Vec::new();
            if data.tts_playing {
                h.push(("说话即打断".into(), VoiceChipAction::None));
            }
            h.push(("Esc 中断".into(), VoiceChipAction::Cancel));
            h.push((format!("{hk} 退出"), VoiceChipAction::Exit));
            (
                if data.tts_playing {
                    SiriPhase::OcTts
                } else {
                    SiriPhase::OcThinking
                },
                badge,
                h,
                false,
            )
        }
        _ => {
            let (badge, h) = if data.session_open {
                (
                    "OpenCoder · 出错".to_string(),
                    vec![
                        ("继续说话重试".into(), VoiceChipAction::None),
                        ("Esc 清除".into(), VoiceChipAction::Cancel),
                        (format!("{hk} 退出"), VoiceChipAction::Exit),
                    ],
                )
            } else {
                (
                    "OpenCoder 失败".to_string(),
                    vec![
                        (format!("{hk} 退出"), VoiceChipAction::Exit),
                        ("Esc 关闭".into(), VoiceChipAction::Exit),
                    ],
                )
            };
            (SiriPhase::Error, badge, h, true)
        }
    };

    let mut blocks = Vec::new();
    let live = data.live_transcript.trim();
    let cmd = data.command.trim();
    let tts = data.tts_text.trim();
    let out = data.output.trim();
    let err = data.last_error.trim();

    if !live.is_empty() {
        blocks.push(VoiceBlock {
            label: "听写：".into(),
            body: live.into(),
            max_lines: 2,
            keep_tail: true,
            primary: true,
        });
    }
    if !cmd.is_empty() {
        blocks.push(VoiceBlock {
            label: "指令：".into(),
            body: cmd.into(),
            max_lines: 2,
            keep_tail: true,
            primary: live.is_empty(),
        });
    }
    if !tts.is_empty() && !is_error {
        blocks.push(VoiceBlock {
            label: "播报：".into(),
            body: tts.into(),
            max_lines: 2,
            keep_tail: true,
            primary: true,
        });
    }
    if is_error {
        blocks.push(VoiceBlock {
            label: "错误：".into(),
            body: if err.is_empty() { "failed" } else { err }.into(),
            max_lines: 3,
            keep_tail: false,
            primary: true,
        });
    } else if !out.is_empty() && out != tts {
        blocks.push(VoiceBlock {
            label: if data.phase_code == 3 {
                "执行："
            } else {
                "回复："
            }
            .into(),
            body: out.into(),
            max_lines: 4,
            keep_tail: true,
            primary: true,
        });
    }

    VoiceCardModel {
        phase,
        badge,
        hints,
        blocks,
        siri_orb: true,
        is_error,
    }
}

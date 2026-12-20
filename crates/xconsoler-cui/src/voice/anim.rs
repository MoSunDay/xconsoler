//! Smooth 60fps animation state interpolator and audio-energy unpacker for the
//! Siri Liquid Glass voice overlay.

use super::palette::{lerp_siri_palette, siri_palette_for, SiriPalette, SiriPhase};

const ATTACK_TAU_SEC: f32 = 0.045;
const RELEASE_TAU_SEC: f32 = 0.180;
const PHASE_MORPH_SEC: f32 = 0.280;
const VOICE_FADE_IN_SEC: f32 = 0.140;
const MAX_DT_SEC: f32 = 0.100;
const TIME_WRAP_SEC: f32 = 3600.0;

/// Live 4-band microphone / TTS energy envelope driving the Siri orb & waves.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioEnergy {
    pub rms: f32,
    pub peak: f32,
    pub bands: [f32; 4],
    pub voiced: bool,
    pub is_tts: bool,
}

/// Unpacks the lock-free `u64` audio telemetry word emitted by `xconsoler-voice`.
pub fn unpack_audio_energy(packed: u64) -> AudioEnergy {
    let byte = |shift: u32| -> f32 { ((packed >> shift) & 0xFF) as f32 / 255.0 };
    let flags = (packed >> 48) & 0xFF;
    AudioEnergy {
        rms: byte(0),
        peak: byte(8),
        bands: [byte(16), byte(24), byte(32), byte(40)],
        voiced: (flags & 0x01) != 0,
        is_tts: (flags & 0x02) != 0,
    }
}

/// Smooth animation clock & interpolation memory owned by a voice overlay host.
#[derive(Debug, Clone)]
pub struct VoiceAnimState {
    pub last_ms: Option<u64>,
    pub time_sec: f32,
    pub energy: AudioEnergy,
    pub from_phase: SiriPhase,
    pub to_phase: SiriPhase,
    pub phase_blend: f32,
    pub fade_alpha: f32,
    pub initialized: bool,
}

/// Output values for one stepped animation frame.
#[derive(Debug, Clone, Copy)]
pub struct VoiceAnimStep {
    pub time_sec: f32,
    pub energy: AudioEnergy,
    pub fade_alpha: f32,
    pub palette_override: Option<SiriPalette>,
}

pub fn new_voice_anim_state() -> VoiceAnimState {
    VoiceAnimState {
        last_ms: None,
        time_sec: 0.0,
        energy: AudioEnergy::default(),
        from_phase: SiriPhase::Idle,
        to_phase: SiriPhase::Idle,
        phase_blend: 1.0,
        fade_alpha: 1.0,
        initialized: false,
    }
}

/// Advances animation state using monotonic timestamp `now_ms`.
pub fn step_voice_anim(
    state: &mut VoiceAnimState,
    phase: SiriPhase,
    raw_energy: AudioEnergy,
    now_ms: u64,
    dark: bool,
) -> VoiceAnimStep {
    let dt = match state.last_ms {
        Some(prev) if now_ms > prev => ((now_ms - prev) as f32 * 0.001).clamp(0.0, MAX_DT_SEC),
        Some(_) => 0.0,
        None => 1.0 / 60.0,
    };
    state.last_ms = Some(now_ms);
    state.time_sec = (state.time_sec + dt) % TIME_WRAP_SEC;

    if !state.initialized {
        state.initialized = true;
        state.from_phase = phase;
        state.to_phase = phase;
        state.phase_blend = 1.0;
        state.fade_alpha = 0.25;
    } else if phase != state.to_phase {
        state.from_phase = state.to_phase;
        state.to_phase = phase;
        state.phase_blend = 0.0;
    }

    if state.phase_blend < 1.0 {
        state.phase_blend = (state.phase_blend + dt / PHASE_MORPH_SEC).min(1.0);
    }
    if state.fade_alpha < 1.0 {
        state.fade_alpha = (state.fade_alpha + dt / VOICE_FADE_IN_SEC).min(1.0);
    }

    let attack = exp_alpha(dt, ATTACK_TAU_SEC);
    let release = exp_alpha(dt, RELEASE_TAU_SEC);
    state.energy.rms = smooth_val(state.energy.rms, sanitize(raw_energy.rms), attack, release);
    state.energy.peak = smooth_val(
        state.energy.peak,
        sanitize(raw_energy.peak),
        attack,
        release,
    );
    for i in 0..4 {
        state.energy.bands[i] = smooth_val(
            state.energy.bands[i],
            sanitize(raw_energy.bands[i]),
            attack,
            release,
        );
    }
    state.energy.voiced = raw_energy.voiced || state.energy.rms >= 0.08;
    state.energy.is_tts = raw_energy.is_tts;

    let palette_override = if state.phase_blend < 0.999 && state.from_phase != state.to_phase {
        let eased = smoothstep(state.phase_blend);
        let a = siri_palette_for(state.from_phase, dark);
        let b = siri_palette_for(state.to_phase, dark);
        Some(lerp_siri_palette(a, b, eased))
    } else {
        None
    };

    VoiceAnimStep {
        time_sec: state.time_sec,
        energy: state.energy,
        fade_alpha: smoothstep(state.fade_alpha),
        palette_override,
    }
}

fn sanitize(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn exp_alpha(dt: f32, tau: f32) -> f32 {
    if dt <= 0.0 || tau <= 0.0 {
        return 0.0;
    }
    (1.0 - (-dt / tau).exp()).clamp(0.0, 1.0)
}

fn smooth_val(prev: f32, target: f32, attack: f32, release: f32) -> f32 {
    let a = if target >= prev { attack } else { release };
    let next = prev + (target - prev) * a;
    if !next.is_finite() || next < 0.001 {
        0.0
    } else {
        next.clamp(0.0, 1.0)
    }
}

fn smoothstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

//! Pure-functional IME (fcitx5 / ibus / Wayland `zwp_text_input_v3`)
//! composition state machine and dismissal/submit guards.
//!
//! While an input method composition (`preedit`) is active, pressing `Esc`,
//! pressing `Enter`, or losing focus must never silently discard the user's
//! pending text or close the launcher unexpectedly. Everything here is plain
//! data + free functions with zero dependency on any IME daemon.

use crate::input::ImeEvent;

/// Active input-method composition snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImeState {
    /// Current uncommitted preedit string (empty when not composing).
    pub preedit: String,
    /// Optional cursor/selection byte range inside `preedit` (UTF-8 aligned).
    pub cursor_bytes: Option<(usize, usize)>,
}

/// Decision for a dismissal trigger (`Esc` or focus loss).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissOutcome {
    /// An active preedit was consumed/committed; keep the launcher open.
    CommitPreedit,
    /// Stay open (no preedit and caller did not opt in to closing).
    KeepOpen,
    /// Safe to close/hide the launcher.
    Close,
}

/// Decision for an `Enter` / submit trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Consume/commit the active preedit first; do not execute yet.
    CommitPreedit,
    /// No composition active; proceed with command/candidate execution.
    Execute,
}

/// True while an IME composition string is currently active.
pub fn is_composing(ime: &ImeState) -> bool {
    !ime.preedit.is_empty()
}

/// Clamp a byte index down to the nearest valid UTF-8 char boundary in `s`.
fn clamp_utf8_boundary(s: &str, idx: usize) -> usize {
    let mut at = idx.min(s.len());
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Produce an updated [`ImeState`] for a new preedit payload.
pub fn apply_preedit(text: &str, cursor_bytes: Option<(usize, usize)>) -> ImeState {
    if text.is_empty() {
        return ImeState::default();
    }
    let clamped = cursor_bytes.map(|(a, b)| {
        let lo = clamp_utf8_boundary(text, a);
        let hi = clamp_utf8_boundary(text, b);
        if lo <= hi {
            (lo, hi)
        } else {
            (hi, lo)
        }
    });
    ImeState {
        preedit: text.to_string(),
        cursor_bytes: clamped,
    }
}

/// Clear the active preedit without committing text.
pub fn cancel_preedit(_ime: &ImeState) -> ImeState {
    ImeState::default()
}

/// Clear the active preedit and return the text that should be inserted into
/// the input buffer (explicit `committed` string wins over pending `preedit`).
pub fn take_commit(ime: &ImeState, committed: Option<&str>) -> (ImeState, String) {
    let text = match committed {
        Some(s) => s.to_string(),
        None => ime.preedit.clone(),
    };
    (ImeState::default(), text)
}

/// Pure transition for one [`ImeEvent`]: returns `(next_state, committed_text)`.
pub fn apply_event(ime: &ImeState, event: &ImeEvent) -> (ImeState, Option<String>) {
    match event {
        ImeEvent::Preedit { text, cursor } => (apply_preedit(text, *cursor), None),
        ImeEvent::Commit(text) => {
            let (next, out) = take_commit(ime, Some(text));
            let emitted = (!out.is_empty()).then_some(out);
            (next, emitted)
        }
        ImeEvent::Cancel => (cancel_preedit(ime), None),
    }
}

/// Decide what a dismissal (`Esc` with `close_on_loss = true`, or a focus-loss
/// event with caller's `close_on_loss` preference) should do.
///
/// An active composition is always committed/consumed first so pending Chinese
/// text is never thrown away and the overlay stays visible.
pub fn on_dismiss(ime: &ImeState, close_on_loss: bool) -> (ImeState, DismissOutcome) {
    if is_composing(ime) {
        return (ImeState::default(), DismissOutcome::CommitPreedit);
    }
    if close_on_loss {
        (ime.clone(), DismissOutcome::Close)
    } else {
        (ime.clone(), DismissOutcome::KeepOpen)
    }
}

/// Decide what a keyboard focus transition (`had_focus -> has_focus`) should do.
pub fn on_focus_loss(
    ime: &ImeState,
    had_focus: bool,
    has_focus: bool,
    close_on_loss: bool,
) -> (ImeState, DismissOutcome) {
    if !(had_focus && !has_focus) {
        return (ime.clone(), DismissOutcome::KeepOpen);
    }
    on_dismiss(ime, close_on_loss)
}

/// Decide what pressing `Enter` should do: while composing, commit the preedit
/// first instead of executing a half-typed query.
pub fn on_submit(ime: &ImeState) -> (ImeState, SubmitOutcome) {
    if is_composing(ime) {
        (ImeState::default(), SubmitOutcome::CommitPreedit)
    } else {
        (ime.clone(), SubmitOutcome::Execute)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preedit_clamps_non_boundary_and_reversed_cursors() {
        let st = apply_preedit("你好", Some((5, 1)));
        assert!(is_composing(&st));
        assert_eq!(st.preedit, "你好");
        assert_eq!(st.cursor_bytes, Some((0, 3)));

        let empty = apply_preedit("", Some((0, 0)));
        assert!(!is_composing(&empty));
        assert_eq!(empty.cursor_bytes, None);
    }

    #[test]
    fn dismiss_and_submit_protect_active_preedit() {
        let st = apply_preedit("nihao", Some((0, 5)));
        let (after_esc, out) = on_dismiss(&st, true);
        assert_eq!(out, DismissOutcome::CommitPreedit);
        assert!(!is_composing(&after_esc));

        let (after_second_esc, out2) = on_dismiss(&after_esc, true);
        assert_eq!(out2, DismissOutcome::Close);
        assert!(!is_composing(&after_second_esc));

        let (after_enter, sub) = on_submit(&st);
        assert_eq!(sub, SubmitOutcome::CommitPreedit);
        assert!(!is_composing(&after_enter));
        assert_eq!(on_submit(&after_enter).1, SubmitOutcome::Execute);
    }

    #[test]
    fn focus_loss_honours_close_flag_and_protects_composition() {
        let composing = apply_preedit("zhongwen", None);
        // Even with close_on_loss = true, losing focus commits preedit and keeps open.
        let (next, out) = on_focus_loss(&composing, true, false, true);
        assert_eq!(out, DismissOutcome::CommitPreedit);
        assert!(!is_composing(&next));

        // Clean focus loss respects close_on_loss.
        let idle = ImeState::default();
        assert_eq!(
            on_focus_loss(&idle, true, false, false).1,
            DismissOutcome::KeepOpen
        );
        assert_eq!(
            on_focus_loss(&idle, true, false, true).1,
            DismissOutcome::Close
        );
        // Non-loss transitions never close.
        assert_eq!(
            on_focus_loss(&idle, false, true, true).1,
            DismissOutcome::KeepOpen
        );
        assert_eq!(
            on_focus_loss(&idle, false, false, true).1,
            DismissOutcome::KeepOpen
        );
    }

    #[test]
    fn apply_event_handles_preedit_commit_and_cancel() {
        let st = ImeState::default();
        let (st, emitted) = apply_event(
            &st,
            &ImeEvent::Preedit {
                text: "wx".to_string(),
                cursor: Some((0, 2)),
            },
        );
        assert!(is_composing(&st));
        assert_eq!(emitted, None);

        let (st2, emitted) = apply_event(&st, &ImeEvent::Commit("微信".to_string()));
        assert!(!is_composing(&st2));
        assert_eq!(emitted.as_deref(), Some("微信"));

        let (st3, emitted) = apply_event(&st, &ImeEvent::Cancel);
        assert!(!is_composing(&st3));
        assert_eq!(emitted, None);
    }
}

//! Wayland `zwp_text_input_v3` (fcitx5 / ibus) IME driver, cursor rectangle
//! synchronization, double-buffered `Done` commit staging, and `--inject-text`
//! script parsing.

use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_seat;
use wayland_client::{Dispatch, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};

use xconsoler_core::ime::{self, ImeState};
use xconsoler_core::input::ImeEvent;
use xconsoler_cui::Rect;

/// Double-buffered `zwp_text_input_v3` staging state (spec mandates applying
/// `preedit_string` / `commit_string` / `delete_surrounding_text` atomically on
/// `Done`).
#[derive(Default)]
pub struct ImeDriver {
    pub manager: Option<ZwpTextInputManagerV3>,
    pub text_input: Option<ZwpTextInputV3>,
    pub enabled: bool,
    pub commit_serial: u32,
    pub min_done_serial: u32,
    pub last_cursor_rect: Option<Rect>,
    pending_preedit: Option<(String, Option<(usize, usize)>)>,
    pending_commit: Option<String>,
    pending_delete: Option<(u32, u32)>,
}

/// Atomic event batch emitted when `zwp_text_input_v3::Event::Done` arrives.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImeDoneBatch {
    pub events: Vec<ImeEvent>,
    pub delete_surrounding: Option<(u32, u32)>,
}

/// Bind optional `zwp_text_input_manager_v3` global.
pub fn bind_manager<D>(globals: &GlobalList, qh: &QueueHandle<D>) -> Option<ZwpTextInputManagerV3>
where
    D: Dispatch<ZwpTextInputManagerV3, ()> + 'static,
{
    globals.bind::<ZwpTextInputManagerV3, D, ()>(qh, 1..=1, ()).ok()
}

/// Create a `zwp_text_input_v3` handle for `seat` once a seat is discovered.
pub fn attach_seat<D>(driver: &mut ImeDriver, seat: &wl_seat::WlSeat, qh: &QueueHandle<D>)
where
    D: Dispatch<ZwpTextInputV3, ()> + 'static,
{
    if driver.text_input.is_none() {
        if let Some(mgr) = driver.manager.as_ref() {
            driver.commit_serial = 0;
            driver.min_done_serial = 0;
            driver.text_input = Some(mgr.get_text_input(seat, qh, ()));
        }
    }
}

/// Handle `zwp_text_input_v3::Event::Enter`: enable IME, set content type,
/// anchor popup at `caret_rect`, and commit.
pub fn on_enter(driver: &mut ImeDriver, proxy: &ZwpTextInputV3, caret_rect: Option<Rect>) {
    driver.enabled = true;
    driver.pending_preedit = None;
    driver.pending_commit = None;
    driver.pending_delete = None;
    proxy.enable();
    proxy.set_content_type(
        zwp_text_input_v3::ContentHint::None,
        zwp_text_input_v3::ContentPurpose::Normal,
    );
    let r = caret_rect.unwrap_or(Rect {
        x: 64,
        y: 16,
        w: 2,
        h: 22,
    });
    proxy.set_cursor_rectangle(r.x, r.y, r.w.max(1) as i32, r.h.max(1) as i32);
    driver.last_cursor_rect = Some(r);
    proxy.commit();
    driver.commit_serial = driver.commit_serial.wrapping_add(1);
    driver.min_done_serial = driver.commit_serial;
}

/// Handle `zwp_text_input_v3::Event::Leave`: disable IME and preserve any
/// uncommitted preedit by committing it into the active input buffer so user
/// text is never silently dropped on focus loss.
pub fn on_leave(
    driver: &mut ImeDriver,
    proxy: &ZwpTextInputV3,
    cur_ime: &ImeState,
) -> (ImeState, Option<String>) {
    driver.enabled = false;
    driver.pending_preedit = None;
    driver.pending_commit = None;
    driver.pending_delete = None;
    driver.last_cursor_rect = None;
    proxy.disable();
    proxy.commit();
    driver.commit_serial = driver.commit_serial.wrapping_add(1);
    driver.min_done_serial = driver.commit_serial;

    if ime::is_composing(cur_ime) {
        let (next, committed) = ime::take_commit(cur_ime, None);
        let emitted = (!committed.is_empty()).then_some(committed);
        (next, emitted)
    } else {
        (ImeState::default(), None)
    }
}

/// Reset remote IME preedit (`disable -> commit -> enable -> commit`) whenever
/// local UI interaction (Esc, Enter, backdrop/input click) force-commits or
/// cancels active preedit so fcitx5/ibus does not duplicate text on the next
/// keystroke.
pub fn reset_preedit(driver: &mut ImeDriver) {
    driver.pending_preedit = None;
    driver.pending_commit = None;
    driver.pending_delete = None;
    if !driver.enabled {
        return;
    }
    let Some(proxy) = driver.text_input.as_ref() else {
        return;
    };
    proxy.disable();
    proxy.commit();
    driver.commit_serial = driver.commit_serial.wrapping_add(1);
    proxy.enable();
    proxy.set_content_type(
        zwp_text_input_v3::ContentHint::None,
        zwp_text_input_v3::ContentPurpose::Normal,
    );
    if let Some(r) = driver.last_cursor_rect {
        proxy.set_cursor_rectangle(r.x, r.y, r.w.max(1) as i32, r.h.max(1) as i32);
    }
    proxy.commit();
    driver.commit_serial = driver.commit_serial.wrapping_add(1);
    driver.min_done_serial = driver.commit_serial;
}

/// Detach and destroy the active `zwp_text_input_v3` proxy (e.g. on seat removal).
pub fn detach_seat(driver: &mut ImeDriver) {
    driver.enabled = false;
    driver.commit_serial = 0;
    driver.min_done_serial = 0;
    driver.pending_preedit = None;
    driver.pending_commit = None;
    driver.pending_delete = None;
    driver.last_cursor_rect = None;
    if let Some(ti) = driver.text_input.take() {
        ti.destroy();
    }
}

/// Stage `PreeditString` until `Done`.
pub fn stage_preedit(
    driver: &mut ImeDriver,
    text: Option<String>,
    cursor_begin: i32,
    cursor_end: i32,
) {
    let text = text.unwrap_or_default();
    let cursor = if cursor_begin >= 0 && cursor_end >= 0 {
        Some((cursor_begin as usize, cursor_end as usize))
    } else {
        None
    };
    driver.pending_preedit = Some((text, cursor));
}

/// Stage `CommitString` until `Done`.
pub fn stage_commit(driver: &mut ImeDriver, text: Option<String>) {
    driver.pending_commit = text.filter(|s| !s.is_empty());
}

/// Stage `DeleteSurroundingText` until `Done`.
pub fn stage_delete_surrounding(driver: &mut ImeDriver, before_bytes: u32, after_bytes: u32) {
    if before_bytes > 0 || after_bytes > 0 {
        driver.pending_delete = Some((before_bytes, after_bytes));
    }
}

/// Flush double-buffered events staged before `zwp_text_input_v3::Event::Done`,
/// discarding stale `Done` notifications emitted while disabled or carrying a
/// serial older than the latest `Enter` / `reset_preedit` commit.
pub fn finish_done_with_serial(driver: &mut ImeDriver, serial: u32) -> Option<ImeDoneBatch> {
    if !driver.enabled || (serial.wrapping_sub(driver.min_done_serial) as i32) < 0 {
        driver.pending_preedit = None;
        driver.pending_commit = None;
        driver.pending_delete = None;
        return None;
    }
    Some(finish_done(driver))
}

/// Flush all double-buffered events staged before `zwp_text_input_v3::Event::Done`.
pub fn finish_done(driver: &mut ImeDriver) -> ImeDoneBatch {
    let mut events = Vec::new();
    let delete_surrounding = driver.pending_delete.take();
    if let Some(committed) = driver.pending_commit.take() {
        events.push(ImeEvent::Commit(committed));
    }
    match driver.pending_preedit.take() {
        Some((text, cursor)) if !text.is_empty() => {
            events.push(ImeEvent::Preedit { text, cursor });
        }
        _ => {
            events.push(ImeEvent::Cancel);
        }
    }
    ImeDoneBatch {
        events,
        delete_surrounding,
    }
}

/// Sync the latest CUI `scene.caret_rect` to `zwp_text_input_v3` so fcitx5 /
/// ibus candidate windows continuously hug the active text caret.
pub fn sync_cursor_rect(driver: &mut ImeDriver, caret_rect: Option<Rect>) {
    let (Some(proxy), Some(r)) = (driver.text_input.as_ref(), caret_rect) else {
        return;
    };
    if !driver.enabled || driver.last_cursor_rect == Some(r) {
        return;
    }
    proxy.set_cursor_rectangle(r.x, r.y, r.w.max(1) as i32, r.h.max(1) as i32);
    proxy.commit();
    driver.commit_serial = driver.commit_serial.wrapping_add(1);
    driver.last_cursor_rect = Some(r);
}

/// Delete `before_bytes` before and `after_bytes` after `caret` (UTF-8 char
/// boundary safe) in `input`.
pub fn apply_delete_surrounding(
    input: &str,
    caret_chars: usize,
    before_bytes: u32,
    after_bytes: u32,
) -> (String, usize) {
    let byte_pos = input
        .char_indices()
        .nth(caret_chars)
        .map(|(b, _)| b)
        .unwrap_or(input.len());
    let mut start = byte_pos.saturating_sub(before_bytes as usize);
    while start > 0 && !input.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = byte_pos.saturating_add(after_bytes as usize).min(input.len());
    while end < input.len() && !input.is_char_boundary(end) {
        end += 1;
    }
    let mut out = String::with_capacity(input.len() - (end - start));
    out.push_str(&input[..start]);
    out.push_str(&input[end..]);
    let new_caret = input[..start].chars().count();
    (out, new_caret)
}

/// One scripted IME/text step parsed from `--inject-text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectTextStep {
    Ime(ImeEvent),
    FocusLoss,
    SleepMs(u64),
}

/// Parse a semicolon-separated `--inject-text` script, e.g.
/// `"preedit:wx;sleep0.1;commit:微信;focus-loss"`.
pub fn parse_inject_text(spec: &str) -> Result<Vec<InjectTextStep>, String> {
    let mut out = Vec::new();
    for raw in spec.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(pre) = raw.strip_prefix("preedit:") {
            out.push(InjectTextStep::Ime(ImeEvent::Preedit {
                text: pre.to_string(),
                cursor: Some((0, pre.len())),
            }));
        } else if let Some(com) = raw
            .strip_prefix("commit:")
            .or_else(|| raw.strip_prefix("text:"))
        {
            out.push(InjectTextStep::Ime(ImeEvent::Commit(com.to_string())));
        } else if raw.eq_ignore_ascii_case("cancel") {
            out.push(InjectTextStep::Ime(ImeEvent::Cancel));
        } else if raw.eq_ignore_ascii_case("focus-loss") {
            out.push(InjectTextStep::FocusLoss);
        } else if let Some(secs_s) = raw.to_ascii_lowercase().strip_prefix("sleep") {
            let secs: f64 = secs_s
                .parse()
                .map_err(|_| format!("invalid sleep duration in {raw:?}"))?;
            if !(0.0..=60.0).contains(&secs) {
                return Err(format!("sleep out of range in {raw:?}"));
            }
            out.push(InjectTextStep::SleepMs((secs * 1000.0).round() as u64));
        } else {
            return Err(format!("unknown --inject-text step {raw:?}"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_buffered_done_flushes_commit_before_preedit_clear() {
        let mut drv = ImeDriver::default();
        stage_preedit(&mut drv, Some("wx".into()), 0, 2);
        let b1 = finish_done(&mut drv);
        assert_eq!(
            b1.events,
            vec![ImeEvent::Preedit {
                text: "wx".into(),
                cursor: Some((0, 2)),
            }]
        );

        // Next Done commits "微信" and clears preedit atomically.
        stage_commit(&mut drv, Some("微信".into()));
        stage_delete_surrounding(&mut drv, 0, 0);
        let b2 = finish_done(&mut drv);
        assert_eq!(
            b2.events,
            vec![ImeEvent::Commit("微信".into()), ImeEvent::Cancel]
        );
        assert_eq!(b2.delete_surrounding, None);
    }

    #[test]
    fn delete_surrounding_respects_utf8_boundaries() {
        let (out, caret) = apply_delete_surrounding("app 微信ok", 6, 3, 2);
        assert_eq!(out, "app 微");
        assert_eq!(caret, 5);
    }

    #[test]
    fn parse_inject_text_parses_preedit_commit_focus_loss_and_sleep() {
        let steps = parse_inject_text("preedit:wx; sleep0.1; commit:微信; focus-loss; cancel")
            .unwrap();
        assert_eq!(
            steps,
            vec![
                InjectTextStep::Ime(ImeEvent::Preedit {
                    text: "wx".into(),
                    cursor: Some((0, 2)),
                }),
                InjectTextStep::SleepMs(100),
                InjectTextStep::Ime(ImeEvent::Commit("微信".into())),
                InjectTextStep::FocusLoss,
                InjectTextStep::Ime(ImeEvent::Cancel),
            ]
        );
        assert!(parse_inject_text("bogus").is_err());
    }

    #[test]
    fn finish_done_with_serial_drops_disabled_and_stale_done_events() {
        let mut drv = ImeDriver::default();
        stage_commit(&mut drv, Some("stale".into()));
        // Disabled driver always drops Done and clears staged events.
        assert_eq!(finish_done_with_serial(&mut drv, 1), None);

        // Enabled with min_done_serial = 5: serial 4 is stale, serial 5 and 6 pass.
        drv.enabled = true;
        drv.commit_serial = 6;
        drv.min_done_serial = 5;
        stage_preedit(&mut drv, Some("old".into()), 0, 3);
        assert_eq!(finish_done_with_serial(&mut drv, 4), None);

        stage_commit(&mut drv, Some("微信".into()));
        let batch = finish_done_with_serial(&mut drv, 5).expect("serial >= min_done_serial");
        assert_eq!(
            batch.events,
            vec![ImeEvent::Commit("微信".into()), ImeEvent::Cancel]
        );
    }
}

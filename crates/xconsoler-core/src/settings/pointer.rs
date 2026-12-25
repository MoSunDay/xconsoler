//! Pure pointer-driven and IME/paste transition helpers for `/settings`.
//!
//! Re-exported from [`super`] so mouse/touch handlers in `xconsoler-cui` /
//! `xconsoler-wayland` reuse the exact same validation and persistence
//! contracts as keyboard navigation.

use crate::settings::{
    clamp_cursor, delete_row, edit_form, rows, selected_alias, toggle, view, Effect, Settings,
};
use crate::settings_form;
use crate::storage::Store;
use crate::textedit;

/// Pointer helper: select `row` (clamped) when no wizard form is open.
pub fn select_row(st: &Settings, store: &Store, row: usize) -> Settings {
    if st.form.is_some() {
        return st.clone();
    }
    let mut next = st.clone();
    next.cursor = row;
    next.status = None;
    clamp_cursor(&mut next, &view(store));
    next
}

/// Pointer helper: select `row` and toggle expand/collapse on an alias row.
pub fn toggle_expand_row(st: &Settings, store: &Store, row: usize) -> Settings {
    if st.form.is_some() {
        return st.clone();
    }
    let aliases = view(store);
    let cur_rows = rows(&aliases, st.expanded);
    let mut next = st.clone();
    next.cursor = row.min(cur_rows.len().saturating_sub(1));
    next.status = None;
    next.expanded = toggle(&cur_rows, &next);
    clamp_cursor(&mut next, &aliases);
    next
}

/// Pointer helper: open the new-alias wizard for the active platform.
pub fn open_new_alias(st: &Settings) -> Settings {
    if st.form.is_some() {
        return st.clone();
    }
    Settings {
        form: Some(settings_form::new_alias(st.platform)),
        status: None,
        ..st.clone()
    }
}

/// Pointer helper: open the context-matching edit wizard for `row`.
pub fn open_edit_row(st: &Settings, store: &Store, row: usize) -> Settings {
    if st.form.is_some() {
        return st.clone();
    }
    let aliases = view(store);
    let cur_rows = rows(&aliases, st.expanded);
    let mut next = select_row(st, store, row);
    next.form = edit_form(&cur_rows, &next, &aliases);
    next
}

/// Pointer helper: open the add-shortcut wizard for `row`'s parent alias.
pub fn open_add_shortcut_row(st: &Settings, store: &Store, row: usize) -> Settings {
    if st.form.is_some() {
        return st.clone();
    }
    let aliases = view(store);
    let cur_rows = rows(&aliases, st.expanded);
    let mut next = select_row(st, store, row);
    next.form = selected_alias(&cur_rows, &next, &aliases)
        .map(|name| settings_form::new_shortcut(&name));
    next
}

/// Pointer helper: delete the item at `row`, reusing the exact same validation
/// and `Effect::Save` / `Effect::RemoveTrigger` persistence contract as `d`.
pub fn delete_at_row(st: &Settings, store: &Store, row: usize) -> (Settings, Store, Effect) {
    if st.form.is_some() {
        return (st.clone(), store.clone(), Effect::None);
    }
    let aliases = view(store);
    let cur_rows = rows(&aliases, st.expanded);
    let sel = select_row(st, store, row);
    let mut next = sel.clone();
    let mut out_store = store.clone();
    let eff = delete_row(&cur_rows, &sel, &mut out_store, &mut next);
    clamp_cursor(&mut next, &view(&out_store));
    (next, out_store, eff)
}

/// Insert IME-committed or pasted text into the active wizard form input.
pub fn insert_form_text(st: &Settings, chunk: &str) -> Settings {
    let mut next = st.clone();
    if let Some(form) = next.form.as_mut() {
        let (text, caret) = textedit::insert_str(&form.input, form.caret, chunk);
        form.input = text;
        form.caret = caret;
        form.error = None;
    }
    next
}

/// Reposition the active wizard form's text caret (e.g. pointer click).
pub fn set_form_caret(st: &Settings, caret: usize) -> Settings {
    let mut next = st.clone();
    if let Some(form) = next.form.as_mut() {
        form.caret = textedit::clamp(&form.input, caret);
    }
    next
}

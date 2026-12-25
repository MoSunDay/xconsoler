//! Colon-command execution (`:add`, `:del`, `:arg`, `:unarg`, `:import-chrome`,
//! `:help`). Split out of [`crate::app`] so the core action router stays thin
//! and well within the file size budget.

use std::path::Path;

use crate::alias;
use crate::app::set_input;
use crate::bookmarks;
use crate::colon::{self, AliasOp};
use crate::state::App;
use crate::storage;

/// Colon-command help shown for `:help` / unknown sub-commands.
const COLON_HELP: &str = "\":add name[,trigger] <linux-cmd> [// <macos-cmd>]\" \u{b7} \":del name\" \u{b7} \":arg name key value\" \u{b7} \":unarg name key\"";

/// Submit a `:` command (`:add` / `:del` / `:arg` / `:unarg` / `:import-chrome` / `:help`).
pub fn submit_colon(app: &mut App, path: &Path) {
    let line = app.input.trim().trim_start_matches(':').trim().to_string();
    match colon::parse(&line) {
        Err(e) => app.status = Some((false, e)),
        Ok(None) => {
            // help / empty / unknown: show usage, keep the input.
            app.status = Some((true, COLON_HELP.to_string()));
        }
        Ok(Some(AliasOp::Add(mut def))) => {
            // `:add t <cmd>` (no `//`) configures one command for both
            // platforms, the colon command's long-standing behavior; an
            // explicit `//`-separated pair (including `// -`) keeps its own
            // macos command. (`/settings` never mirrors: its wizard stores one
            // platform only.)
            let explicit_split = line.split_whitespace().any(|t| t == "//");
            if !explicit_split && def.macos.is_none() {
                def.macos = def.linux.clone();
            }
            if let Some(other) = alias::resolve(&app.store.aliases, &def.name) {
                if !other.name.eq_ignore_ascii_case(&def.name) {
                    app.status = Some((
                        false,
                        format!("name already in use as trigger by {}: {}", other.name, def.name),
                    ));
                    return;
                }
            }
            let mut deduped_triggers: Vec<String> = Vec::with_capacity(def.triggers.len());
            for trig in &def.triggers {
                if trig.eq_ignore_ascii_case(&def.name) {
                    app.status = Some((
                        false,
                        format!("trigger duplicates alias name: {trig}"),
                    ));
                    return;
                }
                if let Some(other) = alias::resolve(&app.store.aliases, trig) {
                    if !other.name.eq_ignore_ascii_case(&def.name) {
                        app.status = Some((
                            false,
                            format!("trigger already in use by {}: {trig}", other.name),
                        ));
                        return;
                    }
                }
                if !deduped_triggers
                    .iter()
                    .any(|seen| seen.eq_ignore_ascii_case(trig))
                {
                    deduped_triggers.push(trig.clone());
                }
            }
            def.triggers = deduped_triggers;
            let label = alias::label(&def);
            match app
                .store
                .aliases
                .iter()
                .position(|d| d.name.eq_ignore_ascii_case(&def.name))
            {
                Some(i) => {
                    def.shortcuts = app.store.aliases[i].shortcuts.clone();
                    app.store.aliases[i] = def;
                }
                None => app.store.aliases.push(def),
            }
            rebuild_aliases(app);
            set_input(app, String::new());
            save_store(app, path, format!("alias added: {label}"));
        }
        Ok(Some(AliasOp::Remove(name))) => {
            match app
                .store
                .aliases
                .iter()
                .position(|d| d.name.eq_ignore_ascii_case(&name))
            {
                Some(i) => {
                    app.store.aliases.remove(i);
                    rebuild_aliases(app);
                    set_input(app, String::new());
                    save_store(app, path, format!("alias removed: {name}"));
                }
                None => app.status = Some((false, format!("alias not found: {name}"))),
            }
        }
        Ok(Some(AliasOp::SetShortcut { name, key, value })) => {
            let canonical = alias::resolve(&app.aliases, &name).map(|d| d.name.clone());
            match canonical {
                None => app.status = Some((false, format!("alias not found: {name}"))),
                Some(cname) => {
                    match alias::set_shortcut(&mut app.store.aliases, &cname, &key, &value) {
                        Ok(prev) => {
                            rebuild_aliases(app);
                            set_input(app, String::new());
                            let verb = if prev.is_some() {
                                "shortcut updated"
                            } else {
                                "shortcut added"
                            };
                            save_store(app, path, format!("{verb}: {cname} {key}"));
                        }
                        Err(e) => app.status = Some((false, e)),
                    }
                }
            }
        }
        Ok(Some(AliasOp::DelShortcut { name, key })) => {
            let canonical = alias::resolve(&app.aliases, &name).map(|d| d.name.clone());
            match canonical {
                None => app.status = Some((false, format!("alias not found: {name}"))),
                Some(cname) => match alias::remove_shortcut(&mut app.store.aliases, &cname, &key) {
                    Ok(()) => {
                        rebuild_aliases(app);
                        set_input(app, String::new());
                        save_store(app, path, format!("shortcut removed: {cname} {key}"));
                    }
                    Err(e) => app.status = Some((false, e)),
                },
            }
        }
        Ok(Some(AliasOp::ImportChrome { target })) => {
            let target = target.unwrap_or_else(|| "br".to_string());
            match alias::resolve(&app.aliases, &target).map(|d| d.name.clone()) {
                None => app.status = Some((false, format!("alias not found: {target}"))),
                Some(cname) => match bookmarks::find_file() {
                    None => {
                        app.status = Some((false, "no chrome bookmarks found".to_string()));
                    }
                    Some(file) => {
                        match bookmarks::plan_and_merge(&mut app.store.aliases, &cname, &file) {
                            Ok(added) => {
                                rebuild_aliases(app);
                                set_input(app, String::new());
                                save_store(
                                    app,
                                    path,
                                    format!("imported {added} chrome bookmarks into {cname}"),
                                );
                            }
                            Err(e) => app.status = Some((false, e)),
                        }
                    }
                },
            }
        }
    }
}

/// Persist the store and report it on the status line: a failed save must not
/// look like a successful edit (the in-memory change would be lost on exit).
fn save_store(app: &mut App, path: &Path, ok: String) {
    app.status = match storage::save(path, &app.store) {
        Ok(()) => Some((true, ok)),
        Err(e) => Some((false, format!("{ok} - but saving failed: {e}"))),
    };
}

/// Recompute the alias view after a store mutation.
fn rebuild_aliases(app: &mut App) {
    app.aliases = app.store.aliases.clone();
}

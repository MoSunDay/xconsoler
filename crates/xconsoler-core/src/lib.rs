//! Toolkit-agnostic core library for `xconsoler`: state, storage, alias/history
//! matching, execution, desktop app launch, built-in plugins, and pure input
//! event dispatch with zero terminal or GUI widget dependencies.

pub mod action;
pub mod alias;
pub mod app;
pub mod app_colon;
pub mod bookmarks;
pub mod clipboard;
pub mod colon;
pub mod commands;
pub mod exec;
pub mod fuzzy;
pub mod history;
pub mod hooks;
pub mod ime;
pub mod input;
pub mod ipc;
pub mod keyspec;
pub mod launch;
pub mod matcher;
pub mod matcher_app;
mod matcher_app_index;
mod matcher_complete;
pub mod platform;
pub mod plugins;
pub mod run;
pub mod run_resolve;
pub mod settings;
pub mod settings_apply;
pub mod settings_form;
pub mod state;
pub mod storage;
pub mod textedit;

#[cfg(test)]
mod bugfix_tests;
#[cfg(test)]
mod bugfix_r4_tests;

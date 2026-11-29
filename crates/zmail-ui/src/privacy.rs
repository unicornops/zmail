//! Privacy mode (#501, ADR 0010): only the selected conversation shows its
//! details; every other row of the message list, search results, Drafts
//! and the Outbox draws placeholder bars instead of its sender, subject
//! and preview, and tells a screen reader only that it is hidden.
//!
//! The mode is app-wide state ([`PrivacyMode`], a GPUI global), because
//! more than the main window follows it: compose windows keep the subject
//! out of their window title, recipient fields offer no suggestions, and
//! new-mail notifications say only "New mail" (`notifications.rs`). The
//! workspace turns it on and off (`TogglePrivacyMode`, Secondary+Shift+P,
//! View → Privacy Mode On/Off, the toolbar's indicator, Settings →
//! Privacy) and saves it in [`PrivacyPreferences`], which the terminal UI
//! shares.
//!
//! [`PrivacyPreferences`]: zmail_core::preferences::PrivacyPreferences

use gpui::{App, Global};

/// Whether privacy mode is on, app-wide.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PrivacyMode(pub(crate) bool);

impl Global for PrivacyMode {}

/// Whether privacy mode is on. Off until the workspace reads the saved
/// choice.
pub(crate) fn is_on(cx: &App) -> bool {
    cx.try_global::<PrivacyMode>().is_some_and(|mode| mode.0)
}

/// Turns privacy mode on or off in every window: notifications follow at
/// once, and every window redraws, so compose windows' titles change too.
/// True when it changed.
pub(crate) fn set(on: bool, cx: &mut App) -> bool {
    if is_on(cx) == on {
        return false;
    }
    cx.set_global(PrivacyMode(on));
    crate::notifications::set_privacy_mode(on, cx);
    cx.refresh_windows();
    true
}

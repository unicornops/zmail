//! Remind Me If No Reply… (#138). Stub for the tests; the dialog lands
//! in the next commit.

use gpui::{AppContext as _, Context, Entity, Window};
use zmail_core::time::HourCycle;

use crate::WorkspaceView;
use crate::components::TextInput;

/// The dialog's state.
pub(crate) struct FollowUpDialog {
    custom: Entity<TextInput>,
}

impl FollowUpDialog {
    pub(crate) fn new(_window: &mut Window, cx: &mut Context<WorkspaceView>) -> Self {
        Self {
            custom: cx.new(TextInput::new),
        }
    }

    /// The labels of the dialog's choices while it shows, for tests.
    #[cfg(test)]
    pub(crate) fn showing(&self, _hour_cycle: HourCycle) -> Option<Vec<String>> {
        None
    }

    /// The field for a typed date and time, for tests.
    #[cfg(test)]
    pub(crate) fn custom_field(&self) -> Entity<TextInput> {
        self.custom.clone()
    }

    /// The typed time's error while the dialog shows one, for tests.
    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&'static str> {
        None
    }
}

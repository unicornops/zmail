//! The search index's background rebuild (#250). Stub: the API the tests
//! drive; implemented in the next commit.

use std::time::Duration;

use zmail_store::search_rebuild::Gate;

use crate::SyncService;

/// How long after the user's last input the rebuild waits.
pub const USER_IDLE_BEFORE_REBUILD: Duration = Duration::from_secs(2);

impl SyncService {
    /// Starts the rebuild. Stub.
    pub fn start_search_index_rebuild(&self) {}

    /// Tells background work the user just did something. Stub.
    pub fn note_user_activity(&self) {}

    /// Whether the rebuild may take its next step now. Stub.
    pub(crate) fn search_rebuild_gate(&self) -> Gate {
        Gate::Go
    }
}

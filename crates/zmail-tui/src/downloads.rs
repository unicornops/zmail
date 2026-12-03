//! Downloading a conversation's message bodies (#665). Opening a
//! conversation whose bodies are not all here downloads them through the
//! sync service. A download cut short at Proton's batch budget (#641) or
//! one that failed is tried again when the conversation is opened again,
//! or with `G` (the desktop app's Download More and Retry). A thread never
//! has two downloads at once, and nothing is tried again by itself: only
//! opening the conversation or `G` starts one. The conversation says while
//! it downloads, when there is more to download, and when the download
//! failed and why, pointing at what can fix it by the kind of failure, as
//! the desktop app's banner does (#718): the account's keys at its sync
//! report under Setup → Accounts, a refused sign-in at signing in again,
//! an unreachable server at the connection, anything else at trying again.

use std::sync::Arc;

use tokio::runtime::Handle;
use zmail_security::terminal::sanitize_line;
use zmail_setup::accounts::{DownloadFailure, download_failure};
use zmail_sync::{BodyDownload, SyncService};

use crate::app::{App, Cmd, CommandEntry, Notice, Screen, entry};

/// The key Download More is on.
pub const DOWNLOAD_MORE_KEY: &str = "G";

/// What a body download calls when it ends: what it stored, or what went
/// wrong.
pub(crate) type DownloadDone = Box<dyn FnOnce(Result<BodyDownload, DownloadError>) + Send>;

/// Why a body download failed: the kind of failure, which says what can
/// fix it, and the error's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadError {
    /// The kind of failure.
    pub failure: DownloadFailure,
    /// The error, with its whole chain.
    pub message: String,
}

/// Starts body downloads: the sync service, or a fake in tests.
pub(crate) trait BodyDownloader: Send + Sync {
    /// Starts downloading the missing bodies of `thread_id`; `done` hears
    /// how it ended.
    fn start(&self, account_id: i64, thread_id: i64, done: DownloadDone);
}

/// The sync service's downloads, run on the background runtime.
pub(crate) struct SyncDownloads {
    pub(crate) sync: SyncService,
    pub(crate) runtime: Handle,
}

impl BodyDownloader for SyncDownloads {
    fn start(&self, account_id: i64, thread_id: i64, done: DownloadDone) {
        let sync = self.sync.clone();
        self.runtime.spawn(async move {
            // Fetching a body only reads from the server, so it runs
            // whichever process syncs.
            let result = sync
                .download_thread_bodies_and_wait(account_id, thread_id)
                .await
                .map_err(|error| DownloadError {
                    failure: download_failure(&error),
                    message: format!("{error:#}"),
                });
            done(result);
        });
    }
}

/// Where a conversation's last body download got to this session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DownloadState {
    /// It is running.
    Running,
    /// It fetched every body it could.
    Downloaded,
    /// It stopped at its batch budget with messages still to download.
    MoreToDownload,
    /// It failed, with the error.
    Failed(DownloadError),
}

/// What a conversation says about its download, above its messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DownloadBanner {
    /// The sentence, filtered.
    pub text: String,
    /// It failed: drawn as a caution.
    pub failed: bool,
    /// The key that downloads again and what it is called ("Download
    /// More", "Retry"); an empty key when the keymap took it away.
    pub action: Option<(String, &'static str)>,
}

/// Why a download starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    /// The user opened the conversation (Message Text, or the preview
    /// moved onto it): a cut-short or failed download is tried again.
    Opened,
    /// The store was read again: only a conversation never tried this
    /// session downloads.
    Reread,
}

impl App {
    /// Starts downloading the missing bodies of `thread_id` when `opening`
    /// calls for it and none is running.
    pub(crate) fn download_if_needed(&mut self, account_id: i64, thread_id: i64, opening: Opening) {
        let start = match self.downloads.get(&thread_id) {
            None => true,
            Some(DownloadState::Running) => false,
            Some(_) => opening == Opening::Opened,
        };
        if start {
            self.start_download(account_id, thread_id);
        }
    }

    /// Starts a download, unless this session downloads nothing. True
    /// when one started.
    fn start_download(&mut self, account_id: i64, thread_id: i64) -> bool {
        let Some(downloader) = self.body_downloads.clone() else {
            return false;
        };
        self.downloads.insert(thread_id, DownloadState::Running);
        let notices = self.notices.0.clone();
        downloader.start(
            account_id,
            thread_id,
            Box::new(move |result| {
                let _ = notices.send(Notice::BodyDownload { thread_id, result });
            }),
        );
        true
    }

    /// A download ended: the conversation shows what it fetched and says
    /// how it went.
    pub(crate) fn download_finished(
        &mut self,
        thread_id: i64,
        result: Result<BodyDownload, DownloadError>,
    ) {
        let state = match result {
            Ok(download) if download.more_to_download => DownloadState::MoreToDownload,
            Ok(_) => DownloadState::Downloaded,
            Err(error) => DownloadState::Failed(error),
        };
        self.downloads.insert(thread_id, state);
        if let Some((open, account_id)) = self
            .message
            .as_ref()
            .map(|state| (state.conversation.thread_id, state.conversation.account_id))
            && open == thread_id
        {
            self.reload_message(thread_id, account_id);
        }
        if self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.thread_id == thread_id)
        {
            self.preview = None;
        }
    }

    /// The conversation `G` downloads: the open one in Message Text, the
    /// one under the cursor in the Message Index.
    fn download_target(&self) -> Option<(i64, i64)> {
        match self.screen {
            Screen::Message => self
                .message
                .as_ref()
                .map(|state| (state.conversation.thread_id, state.conversation.account_id)),
            Screen::Index => self
                .index
                .entries
                .get(self.index.cursor)
                .map(|entry| (entry.thread_id, entry.account_id)),
            _ => None,
        }
    }

    /// Whether `G` has something to download here: the conversation has
    /// bodies missing, or a download of it ran this session and did not
    /// fetch everything.
    pub(crate) fn can_download_more(&self) -> bool {
        let Some((thread_id, _)) = self.download_target() else {
            return false;
        };
        if matches!(
            self.downloads.get(&thread_id),
            Some(DownloadState::Running | DownloadState::MoreToDownload | DownloadState::Failed(_))
        ) {
            return true;
        }
        let shown = match self.screen {
            Screen::Message => self.message.as_ref().map(|state| &state.conversation),
            _ => self.preview.as_ref(),
        };
        shown.is_some_and(|conversation| {
            conversation.thread_id == thread_id && conversation.missing_bodies
        })
    }

    /// `G`: downloads the rest of the conversation (Download More), or
    /// tries a failed download again (Retry).
    pub(crate) fn download_more(&mut self) {
        let Some((thread_id, account_id)) = self.download_target() else {
            return;
        };
        if self.downloads.get(&thread_id) == Some(&DownloadState::Running) {
            self.status = Some("This conversation is downloading already".to_owned());
            return;
        }
        let missing = match self.store.messages_missing_bodies(thread_id) {
            Ok(missing) => missing.unwrap_or_default(),
            Err(error) => return self.report(error),
        };
        if missing.is_empty() {
            self.downloads.insert(thread_id, DownloadState::Downloaded);
            self.status = Some("Every message in this conversation is downloaded".to_owned());
            return;
        }
        self.status = Some(if self.start_download(account_id, thread_id) {
            "Downloading the rest of this conversation".to_owned()
        } else {
            "Couldn't download: this session doesn't connect to mail servers".to_owned()
        });
    }

    /// What the conversation `thread_id` says about its download, if
    /// anything.
    pub(crate) fn download_banner(&self, thread_id: i64) -> Option<DownloadBanner> {
        let key = || self.key_label(self.screen, Cmd::DownloadMore, DOWNLOAD_MORE_KEY);
        match self.downloads.get(&thread_id)? {
            DownloadState::Running => Some(DownloadBanner {
                text: "Downloading the rest of this conversation".to_owned(),
                failed: false,
                action: None,
            }),
            DownloadState::Downloaded => None,
            DownloadState::MoreToDownload => Some(DownloadBanner {
                text: "More to download: some messages in this conversation still show a \
                       preview. Zmail downloads large conversations a part at a time."
                    .to_owned(),
                failed: false,
                action: Some((key(), "Download More")),
            }),
            DownloadState::Failed(error) => Some(DownloadBanner {
                text: download_failed_text(error),
                failed: true,
                action: Some((key(), "Retry")),
            }),
        }
    }

    /// The command bar's `G`, while it has something to download.
    pub(crate) fn download_more_entry(&self) -> Option<CommandEntry> {
        if !self.can_download_more() {
            return None;
        }
        let failed = self
            .download_target()
            .and_then(|(thread_id, _)| self.downloads.get(&thread_id))
            .is_some_and(|state| matches!(state, DownloadState::Failed(_)));
        let label = if failed { "Retry" } else { "DownldMore" };
        Some(entry(DOWNLOAD_MORE_KEY, label, Cmd::DownloadMore))
    }
}

/// What a conversation whose download failed says, by the kind of failure
/// (#718), with the desktop app's advice. The error is shown with it, as
/// a terminal has nowhere else to show it, except for a key failure: its
/// long detail is the account's sync report under Setup → Accounts, which
/// names the key and why.
pub(crate) fn download_failed_text(error: &DownloadError) -> String {
    let why = || sanitize_line(error.message.trim_end_matches('.'));
    match error.failure {
        DownloadFailure::Keys => "Couldn't download this conversation: Zmail couldn't unlock this \
                                  account's keys. Zmail is showing the preview it has. Its sync \
                                  report in Setup \u{2192} Accounts says which, and why."
            .to_owned(),
        DownloadFailure::SignIn => format!(
            "Couldn't download this conversation: {}. Zmail is showing the preview it has. Sign \
             in to this account again in Setup \u{2192} Accounts, then try again.",
            why()
        ),
        DownloadFailure::Unreachable => format!(
            "Couldn't download this conversation: {}. Zmail is showing the preview it has. Check \
             your connection, then try again.",
            why()
        ),
        DownloadFailure::Other => format!(
            "Couldn't download this conversation: {}. Zmail is showing the preview it has. Try \
             again in a moment.",
            why()
        ),
    }
}

/// The sync service's downloader, when this session connects to mail
/// servers.
pub(crate) fn sync_downloads(
    sync: Option<&SyncService>,
    runtime: Option<&Handle>,
) -> Option<Arc<dyn BodyDownloader>> {
    Some(Arc::new(SyncDownloads {
        sync: sync?.clone(),
        runtime: runtime?.clone(),
    }))
}

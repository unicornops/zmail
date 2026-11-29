//! Changing an account's automatic reply on its JMAP server (#138), when
//! the user saves one; the sync reads it with the account's mail
//! (`zmail_jmap::discover_and_sync`) and records it in the store.

use anyhow::{Context, Result, bail};
use zmail_core::{
    ProtocolKind,
    auto_reply::{AutoReply, AutoReplyChange},
};

use crate::SyncService;

impl SyncService {
    /// Sends `change` to the account's server and records the automatic
    /// reply the server then holds, which it returns. An empty change,
    /// an account that isn't a JMAP account and a server that doesn't
    /// offer automatic replies are errors before anything is sent; the
    /// server's refusal is the error, with its reason.
    ///
    /// Runs on the background runtime; awaiting it from another executor
    /// only waits for it.
    pub async fn set_auto_reply_and_wait(
        &self,
        account_id: i64,
        change: AutoReplyChange,
    ) -> Result<AutoReply> {
        let service = self.clone();
        self.inner
            .handle
            .spawn(async move { service.set_auto_reply(account_id, &change).await })
            .await
            .context("the automatic reply worker exited before returning a result")?
    }

    async fn set_auto_reply(&self, account_id: i64, change: &AutoReplyChange) -> Result<AutoReply> {
        if change.is_empty() {
            bail!("nothing changed");
        }
        let target = self
            .inner
            .store
            .sync_target(account_id)?
            .context("that account no longer exists")?;
        if target.protocol != ProtocolKind::Jmap {
            bail!("Zmail sets automatic replies on JMAP accounts only");
        }
        let secret = self.connect_secret(&target).await?;
        let reply = zmail_jmap::update_auto_reply(&target, &secret, change).await?;
        self.inner
            .store
            .record_auto_reply(account_id, Some(&reply))?;
        Ok(reply)
    }
}

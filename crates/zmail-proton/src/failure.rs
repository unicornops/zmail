//! What kind of failure a Proton error is, for what the frontends say
//! when something the user asked for fails (#718): a message body that
//! could not be downloaded, say. The error's own words go to the logs and
//! Copy Diagnostics; this only tells the kinds the user can act on apart.

use zmail_proton_api::Error;

/// A kind of Proton failure the user can do something about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The account's keys did not unlock: a wrong or changed mailbox
    /// password, or a key Zmail could not unlock. The account's status
    /// names the key and why (#704).
    Keys,
    /// Proton could not be reached, or the connection dropped.
    Unreachable,
    /// The session has ended: only signing in again fixes it.
    SignIn,
}

/// The kind of the first Proton error in `error`'s chain, if it is one of
/// [`FailureKind`]'s; `None` for any other error.
pub fn failure_kind(error: &anyhow::Error) -> Option<FailureKind> {
    let proton = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<Error>())?;
    match proton {
        Error::KeyPasswordWrong
        | Error::KeyUnlock(_)
        | Error::Key(_)
        | Error::MailboxPasswordRequired => Some(FailureKind::Keys),
        Error::Network(_) => Some(FailureKind::Unreachable),
        Error::RefreshTokenInvalid(_) | Error::Deauthenticated(_) => Some(FailureKind::SignIn),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use zmail_proton_api::{ApiError, Code, KeyUnlockError, KeyUnlockFailure};

    use super::*;

    fn api_error(code: Code) -> ApiError {
        ApiError {
            status: 401,
            code,
            message: "nope".to_owned(),
            details: None,
        }
    }

    /// Each kind is found under the context the download adds, and any
    /// other error is none of them.
    #[tokio::test]
    async fn tells_key_network_and_session_failures_apart() {
        let wrapped =
            |error: Error| anyhow::Error::new(error).context("downloading conversation 7");
        let unlock = KeyUnlockError {
            key_id: "user-key".to_owned(),
            fingerprint: None,
            primary: true,
            failure: KeyUnlockFailure::Malformed,
            detail: "bad armor".to_owned(),
        };
        assert_eq!(
            failure_kind(&wrapped(Error::KeyUnlock(unlock))),
            Some(FailureKind::Keys)
        );
        assert_eq!(
            failure_kind(&wrapped(Error::KeyPasswordWrong)),
            Some(FailureKind::Keys)
        );
        assert_eq!(
            failure_kind(&wrapped(Error::RefreshTokenInvalid(api_error(
                Code::AUTH_REFRESH_TOKEN_INVALID
            )))),
            Some(FailureKind::SignIn)
        );
        assert_eq!(
            failure_kind(&wrapped(Error::Deauthenticated(Box::new(Error::Api(
                api_error(Code::AUTH_REFRESH_TOKEN_INVALID)
            ))))),
            Some(FailureKind::SignIn)
        );
        assert_eq!(
            failure_kind(&wrapped(Error::Api(api_error(
                Code::AUTH_REFRESH_TOKEN_INVALID
            )))),
            None
        );
        assert_eq!(
            failure_kind(&anyhow::anyhow!("thread 7 does not exist")),
            None
        );

        // Nothing listens on the port, so the request never connects.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let url = format!("https://{}", listener.local_addr().expect("its address"));
        drop(listener);
        let manager = zmail_proton_api::Manager::new(zmail_proton_api::mock::config(&url, None))
            .expect("manager");
        let error = manager
            .new_client("uid", "access", "refresh")
            .get_user()
            .await
            .expect_err("nothing listens");
        assert!(error.is_network(), "{error:?}");
        assert_eq!(
            failure_kind(&wrapped(error)),
            Some(FailureKind::Unreachable)
        );
    }
}

//! Credentials: HTTP Basic, a bearer token, or a source of bearer tokens
//! that can refresh one the server no longer accepts.

use std::{fmt, future::Future, pin::Pin, sync::Arc};

use base64::Engine as _;
use zeroize::Zeroizing;

use crate::error::Error;

/// What a [`TokenSource`] is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TokenRequest {
    /// The token to use now; a cached one will do.
    Current,
    /// A new token: the server answered 401 to the last one.
    Refresh,
}

/// The error of a [`TokenSource`].
pub type TokenError = Box<dyn std::error::Error + Send + Sync>;

/// A source of bearer tokens, for credentials that expire (OAuth 2.0
/// access tokens, say).
///
/// The client asks for the [`Current`](TokenRequest::Current) token
/// before each request. When the server answers 401 it asks once for a
/// [`Refresh`](TokenRequest::Refresh) and sends the request again with
/// the new token; a second 401 is the request's answer.
pub trait TokenSource: Send + Sync {
    /// The bearer token, without the `Bearer ` prefix, in a buffer that
    /// wipes it when dropped.
    fn token(
        &self,
        request: TokenRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Zeroizing<String>, TokenError>> + Send + '_>>;
}

/// How requests are authenticated (RFC 8620 section 8.2 leaves the
/// scheme to the server).
///
/// `Debug` never prints a secret. The password and the bearer token are
/// held in buffers that wipe them when dropped ([`Zeroizing`]), and so is
/// each `Authorization` value made from them until it is handed to the
/// transport, whose copy is the transport's to look after.
#[derive(Clone, Default)]
#[non_exhaustive]
pub enum Credentials {
    /// No `Authorization` header.
    #[default]
    None,
    /// HTTP Basic (RFC 7617).
    Basic {
        /// The user name.
        username: String,
        /// The password.
        password: Zeroizing<String>,
    },
    /// A fixed bearer token (RFC 6750).
    Bearer(Zeroizing<String>),
    /// Bearer tokens from a source that can refresh them.
    BearerSource(Arc<dyn TokenSource>),
}

impl Credentials {
    /// HTTP Basic credentials. The password is moved into a buffer that
    /// wipes it when the credentials are dropped; a `&str` is copied
    /// there, and the caller's own copy is the caller's to wipe.
    pub fn basic(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self::Basic {
            username: username.into(),
            password: Zeroizing::new(password.into()),
        }
    }

    /// A fixed bearer token, kept as [`Self::basic`] keeps a password.
    pub fn bearer(token: impl Into<String>) -> Self {
        Self::Bearer(Zeroizing::new(token.into()))
    }

    /// Bearer tokens from `source`.
    pub fn bearer_source(source: impl TokenSource + 'static) -> Self {
        Self::BearerSource(Arc::new(source))
    }

    /// Whether fixed credentials can be sent at all: a bearer token
    /// that is empty or has characters an HTTP header cannot carry is
    /// [`Error::InvalidCredentials`]. A client refuses such a token
    /// before every request anyway; this is for saying so before any
    /// other work. A [`TokenSource`]'s tokens are checked as it gives
    /// them.
    pub fn check(&self) -> Result<(), Error> {
        match self {
            Self::Bearer(token) => bearer(token).map(drop),
            _ => Ok(()),
        }
    }

    /// Whether a 401 is worth a second attempt with a refreshed token.
    pub(crate) fn can_refresh(&self) -> bool {
        matches!(self, Self::BearerSource(_))
    }

    /// The `Authorization` header value, if any, in a buffer that wipes
    /// it when dropped. Every step of making it (the `user:password`
    /// pair, its base64) is wiped too.
    pub(crate) async fn authorization(
        &self,
        request: TokenRequest,
    ) -> Result<Option<Zeroizing<String>>, Error> {
        match self {
            Self::None => Ok(None),
            Self::Basic { username, password } => {
                let mut pair =
                    Zeroizing::new(String::with_capacity(username.len() + 1 + password.len()));
                pair.push_str(username);
                pair.push(':');
                pair.push_str(password);
                let encoded =
                    Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(&*pair));
                let mut header = Zeroizing::new(String::with_capacity(6 + encoded.len()));
                header.push_str("Basic ");
                header.push_str(&encoded);
                Ok(Some(header))
            }
            Self::Bearer(token) => bearer(token).map(Some),
            Self::BearerSource(source) => {
                let token = source.token(request).await.map_err(Error::Token)?;
                bearer(&token).map(Some)
            }
        }
    }
}

/// `Bearer {token}`, refused when the token could not be a header value
/// (control characters would let it add headers of its own).
fn bearer(token: &str) -> Result<Zeroizing<String>, Error> {
    if token.is_empty() || !token.bytes().all(|byte| (0x20..0x7f).contains(&byte)) {
        return Err(Error::InvalidCredentials);
    }
    let mut header = Zeroizing::new(String::with_capacity(7 + token.len()));
    header.push_str("Bearer ");
    header.push_str(token);
    Ok(header)
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Basic { username, .. } => f
                .debug_struct("Basic")
                .field("username", username)
                .field("password", &"<redacted>")
                .finish(),
            Self::Bearer(_) => f.write_str("Bearer(<redacted>)"),
            Self::BearerSource(_) => f.write_str("BearerSource(..)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Polls a future that never waits.
    fn now<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("the future waited"),
        }
    }

    /// RFC 7617 section 2's example: `Aladdin` and `open sesame`.
    #[test]
    fn basic_credentials_are_encoded_as_rfc_7617_has_them() {
        let header =
            now(Credentials::basic("Aladdin", "open sesame").authorization(TokenRequest::Current))
                .expect("a header");
        assert_eq!(
            header.as_ref().map(|header| header.as_str()),
            Some("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==")
        );
        assert_eq!(
            now(Credentials::None.authorization(TokenRequest::Current)).expect("none"),
            None
        );
    }

    #[test]
    fn a_token_that_cannot_be_a_header_is_refused() {
        let header = now(Credentials::bearer("abc.def-123").authorization(TokenRequest::Current))
            .expect("a header");
        assert_eq!(
            header.as_ref().map(|header| header.as_str()),
            Some("Bearer abc.def-123")
        );
        for bad in ["token\r\nX-Evil: 1", "", "tok\u{e9}n", "a\tb"] {
            assert!(matches!(
                now(Credentials::bearer(bad).authorization(TokenRequest::Current)),
                Err(Error::InvalidCredentials)
            ));
        }
    }

    fn wiped_on_drop<T: zeroize::ZeroizeOnDrop>(_: &T) {}

    /// A token from a source, kept in a buffer that wipes it.
    struct Source;

    impl TokenSource for Source {
        fn token(
            &self,
            _: TokenRequest,
        ) -> Pin<Box<dyn Future<Output = Result<crate::Zeroizing<String>, TokenError>> + Send + '_>>
        {
            Box::pin(async { Ok(crate::Zeroizing::new("from-the-source".to_owned())) })
        }
    }

    /// The password and tokens credentials hold, and the `Authorization`
    /// values made from them, are wiped when dropped.
    #[test]
    fn secrets_are_held_in_buffers_that_wipe_them() {
        let Credentials::Basic { password, .. } = Credentials::basic("rob", "hunter2") else {
            panic!("basic credentials");
        };
        wiped_on_drop(&password);
        assert_eq!(password.as_str(), "hunter2");
        let Credentials::Bearer(token) = Credentials::bearer("s3cret-token") else {
            panic!("a bearer token");
        };
        wiped_on_drop(&token);
        assert_eq!(token.as_str(), "s3cret-token");

        for credentials in [
            Credentials::basic("rob", "hunter2"),
            Credentials::bearer("s3cret-token"),
            Credentials::bearer_source(Source),
        ] {
            let header = now(credentials.authorization(TokenRequest::Current))
                .expect("a header")
                .expect("credentials");
            wiped_on_drop(&header);
        }
        let header = now(Credentials::bearer_source(Source).authorization(TokenRequest::Refresh))
            .expect("a header")
            .expect("credentials");
        assert_eq!(header.as_str(), "Bearer from-the-source");
    }

    #[test]
    fn debug_output_has_no_secrets() {
        let basic = format!("{:?}", Credentials::basic("rob", "hunter2"));
        assert!(
            basic.contains("rob") && !basic.contains("hunter2"),
            "{basic}"
        );
        let bearer = format!("{:?}", Credentials::bearer("s3cret-token"));
        assert!(!bearer.contains("s3cret"), "{bearer}");
    }
}

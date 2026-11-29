//! Live tests for `zmail-proton-api` against the Proton harness
//! (go-proton-api's fake server, `scripts/proton-harness.sh`).
//!
//! They run the real client end to end: TLS to the harness CA, SRP login
//! with the modulus signature check and server proof, token refresh,
//! logout, key salts and unlocking the seeded account's RSA user and
//! address keys. The fake server differs from Proton in a few places (a
//! wrong password is a bare 401, not code 8002), which the assertions
//! allow for.
//!
//! The error-path tests arm faults through the harness's control API
//! (rate limiting with `Retry-After`, refused app versions, dropped
//! connections) and check what the client retries and what it reports.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use zmail_proton_api::{
    AppVersion, ClientConfig, Code, Error, Manager, PasswordMode, key_password, unlock,
};
use zmail_test_support::{
    ProtonHarness, ProtonHarnessDrop, ProtonHarnessFault, ProtonHarnessRequest, live_harness_lock,
};

fn manager(harness: &ProtonHarness) -> Result<Manager> {
    let config = ClientConfig::for_test_harness(harness.base_url(), &harness.ca_pem()?)?
        .with_app_version(AppVersion::zmail(env!("CARGO_PKG_VERSION"))?);
    Ok(Manager::new(config)?)
}

fn block_on<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    runtime()?.block_on(future)
}

/// A runtime for tests that call the harness's (blocking) control API
/// between requests, so they need more than one `block_on`.
fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

/// The requests the harness saw to `method path`, oldest first.
fn requests_to(
    harness: &ProtonHarness,
    method: &str,
    path: &str,
) -> Result<Vec<ProtonHarnessRequest>> {
    Ok(harness
        .requests()?
        .into_iter()
        .filter(|request| request.method == method && request.path == path)
        .collect())
}

#[test]
#[ignore = "requires docker (or PROTON_HARNESS_MODE=native and Go) and the Proton harness"]
fn logs_in_refreshes_and_logs_out() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = ProtonHarness::start()?;
    let state = harness.state().clone();
    let manager = manager(&harness)?;

    block_on(async {
        let (client, auth) = manager
            .login(harness.username(), harness.password())
            .await
            .with_context(|| format!("login failed; server log:\n{}", harness.logs()))?;
        ensure!(auth.user_id == state.user_id, "unexpected user: {auth:?}");
        ensure!(
            !auth.two_fa.enabled.has_totp(),
            "the seeded user has no 2FA"
        );
        ensure!(auth.password_mode == PasswordMode::One);
        let user = client.get_user().await?;
        ensure!(user.id == state.user_id && user.name == harness.username());

        // Resume the session from its UID and refresh token, as Zmail does
        // after a restart.
        let (resumed, refreshed) = manager
            .new_client_with_refresh(&auth.uid, &auth.refresh_token)
            .await
            .context("refresh failed")?;
        ensure!(refreshed.uid == auth.uid);
        ensure!(
            refreshed.refresh_token != auth.refresh_token,
            "refresh token not rotated"
        );
        resumed.get_user().await.context("user after refresh")?;

        // After logout the session is gone on the server too.
        resumed.auth_delete().await.context("logout failed")?;
        ensure!(
            resumed.get_user().await.is_err(),
            "the session still works after logout"
        );
        Ok(())
    })
}

#[test]
#[ignore = "requires docker (or PROTON_HARNESS_MODE=native and Go) and the Proton harness"]
fn rejects_a_wrong_password() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = ProtonHarness::start()?;
    let manager = manager(&harness)?;

    block_on(async {
        let error = manager
            .login(harness.username(), "not the password")
            .await
            .err()
            .context("a wrong password logged in")?;
        // Proton answers 8002; the fake server answers a bare 401.
        ensure!(
            matches!(error, Error::PasswordWrong(_)) || error.status() == Some(401),
            "unexpected error: {error:?}"
        );
        Ok(())
    })
}

#[test]
#[ignore = "requires docker (or PROTON_HARNESS_MODE=native and Go) and the Proton harness"]
fn unlocks_user_and_address_keys() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = ProtonHarness::start()?;
    let state = harness.state().clone();
    let manager = manager(&harness)?;

    block_on(async {
        let (client, auth) = manager
            .login(harness.username(), harness.password())
            .await
            .with_context(|| format!("login failed; server log:\n{}", harness.logs()))?;
        let key_pass = key_password(auth.password_mode, harness.password(), None)?;
        let user = client.get_user().await?;
        ensure!(user.keys.primary().is_some(), "the user has no primary key");

        let salted = client
            .salted_key_pass(&user, key_pass)
            .await
            .context("salting the key password")?;
        ensure!(salted.as_bytes().len() == 31);
        ensure!(
            matches!(
                client.salted_key_pass(&user, "not the password").await,
                Err(Error::KeyPasswordWrong)
            ),
            "a wrong key password unlocked the user keys"
        );

        let addresses = client.get_addresses().await?;
        let emails: Vec<&str> = addresses.iter().map(|a| a.email.as_str()).collect();
        let expected: Vec<&str> = state.addresses.iter().map(|a| a.email.as_str()).collect();
        ensure!(emails == expected, "addresses {emails:?} != {expected:?}");

        let account = unlock(&user, &addresses, &salted).context("unlocking the account")?;
        ensure!(!account.user.is_empty());
        for address in &state.addresses {
            let keyring = account
                .addresses
                .get(&address.id)
                .with_context(|| format!("no keys unlocked for {}", address.email))?;
            ensure!(!keyring.is_empty());
        }
        Ok(())
    })
}

#[test]
#[ignore = "requires docker (or PROTON_HARNESS_MODE=native and Go) and the Proton harness"]
fn waits_out_rate_limiting_as_retry_after_asks() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = ProtonHarness::start()?;
    let state = harness.state().clone();
    let manager = manager(&harness)?;
    let runtime = runtime()?;
    let (client, _) = runtime
        .block_on(manager.login(harness.username(), harness.password()))
        .with_context(|| format!("login failed; server log:\n{}", harness.logs()))?;

    // Proton answers 429 with how long to wait; the client waits at least
    // that long (plus jitter), then asks again.
    harness.clear_requests()?;
    harness
        .arm_fault(&ProtonHarnessFault::answer("GET", "/core/v4/users", 429, 0).retry_after(2))?;
    let started = Instant::now();
    let user = runtime
        .block_on(client.get_user())
        .context("the request after the rate limiting")?;
    let waited = started.elapsed();
    ensure!(user.id == state.user_id, "unexpected user {}", user.id);
    ensure!(
        waited >= Duration::from_secs(2),
        "retried after {waited:?}, before Retry-After"
    );
    let users = requests_to(&harness, "GET", "/core/v4/users")?;
    ensure!(
        users.len() == 2 && users[0].fault && users[0].status == 429 && users[1].status == 200,
        "one refusal, then one retry: {users:?}"
    );
    ensure!(
        harness.faults()?.iter().all(|fault| fault.remaining == 0),
        "the fault was not used"
    );
    Ok(())
}

#[test]
#[ignore = "requires docker (or PROTON_HARNESS_MODE=native and Go) and the Proton harness"]
fn stops_when_proton_refuses_the_app_version() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = ProtonHarness::start()?;
    let manager = manager(&harness)?;
    let runtime = runtime()?;

    // 5002, "Invalid app version": the sign-in stops at once with an
    // app-version error and is not retried (ADR 0004).
    harness.clear_requests()?;
    harness.arm_fault(
        &ProtonHarnessFault::answer("POST", "/auth/v4/info", 400, 5002)
            .message("Invalid app version"),
    )?;
    let error = runtime
        .block_on(manager.login(harness.username(), harness.password()))
        .err()
        .context("signed in despite the refused app version")?;
    ensure!(
        matches!(error, Error::AppVersion(_)) && error.code() == Some(Code(5002)),
        "unexpected error: {error:?}"
    );
    ensure!(
        error
            .to_string()
            .contains("Proton did not accept this version of Zmail"),
        "{error}"
    );
    ensure!(
        requests_to(&harness, "POST", "/auth/v4/info")?.len() == 1
            && requests_to(&harness, "POST", "/auth/v4")?.is_empty(),
        "retried or carried on: {:?}",
        harness.requests()?
    );

    // 2064, an app version naming a product Proton does not know: the
    // sign-in stops with Proton's own words, and is not retried either.
    harness.clear_requests()?;
    harness.arm_fault(
        &ProtonHarnessFault::answer("POST", "/auth/v4", 400, 2064)
            .message("Product `zmail` is not valid"),
    )?;
    let error = runtime
        .block_on(manager.login(harness.username(), harness.password()))
        .err()
        .context("signed in despite the refused platform")?;
    ensure!(
        error.code() == Some(Code(2064)) && error.status() == Some(400),
        "unexpected error: {error:?}"
    );
    ensure!(
        error.to_string().contains("Product `zmail` is not valid"),
        "{error}"
    );
    ensure!(
        requests_to(&harness, "POST", "/auth/v4")?.len() == 1,
        "retried: {:?}",
        harness.requests()?
    );

    // With the faults used up the account signs in as before.
    runtime
        .block_on(manager.login(harness.username(), harness.password()))
        .with_context(|| format!("login failed; server log:\n{}", harness.logs()))?;
    Ok(())
}

#[test]
#[ignore = "requires docker (or PROTON_HARNESS_MODE=native and Go) and the Proton harness"]
fn retries_a_dropped_connection_only_when_it_is_safe_to() -> Result<()> {
    let _harness_lock = live_harness_lock();
    let harness = ProtonHarness::start()?;
    let state = harness.state().clone();
    let manager = manager(&harness)?;
    let runtime = runtime()?;
    let (client, _) = runtime
        .block_on(manager.login(harness.username(), harness.password()))
        .with_context(|| format!("login failed; server log:\n{}", harness.logs()))?;

    // A GET can be repeated: the dropped one is retried, and works.
    harness.clear_requests()?;
    harness.arm_fault(&ProtonHarnessFault::drop_connection(
        "GET",
        "/core/v4/users",
        ProtonHarnessDrop::Before,
    ))?;
    let user = runtime
        .block_on(client.get_user())
        .context("the GET after a dropped connection")?;
    ensure!(user.id == state.user_id);
    let users = requests_to(&harness, "GET", "/core/v4/users")?;
    ensure!(
        users.len() == 2 && users[0].fault && users[0].status == 0 && users[1].status == 200,
        "one drop, then one retry: {users:?}"
    );

    // The sign-in's POST reached the server, which made a session, but the
    // answer never came back: the client reports the network error and
    // does not sign in again on its own.
    harness.clear_requests()?;
    harness.arm_fault(&ProtonHarnessFault::drop_connection(
        "POST",
        "/auth/v4",
        ProtonHarnessDrop::After,
    ))?;
    let error = runtime
        .block_on(manager.login(harness.username(), harness.password()))
        .err()
        .context("signed in without the answer")?;
    ensure!(error.is_network(), "unexpected error: {error:?}");
    ensure!(
        error.to_string().starts_with("could not reach Proton"),
        "{error}"
    );
    ensure!(
        requests_to(&harness, "POST", "/auth/v4")?.len() == 1,
        "the sign-in was repeated: {:?}",
        harness.requests()?
    );
    Ok(())
}

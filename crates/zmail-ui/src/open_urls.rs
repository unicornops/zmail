//! `mailto:` links handed to the running app (#457): by the system's
//! open-URL event (GPUI's `Application::on_open_urls`; macOS sends a link
//! this way, at launch and while Zmail runs), and by a second launch,
//! which hands its link to this process instead of starting another
//! window (`zmail-app`'s `single_instance`). Each link opens a compose
//! window on a new draft filled from it.
//!
//! Links come through a channel ([`url_channel`]), since neither source
//! runs with the app at hand. Every link is parsed by
//! [`zmail_security::mailto::parse_mailto`], the parser the command line
//! uses; anything else is dropped. A link that arrives before the store is
//! unlocked waits ([`OpenUrlInbox::held`]) and opens once the main window
//! does.
//!
//! A link that arrives before any account exists waits too (#640): the
//! account setup says so, and the link opens once the first account is
//! added and the setup has finished. It waits in memory only: quitting
//! Zmail before adding an account drops it, as a link clicked while no
//! mail app runs is.
//!
//! The same channel carries a second launch with no link
//! ([`UrlSender::bring_forward`]): the app comes to the front with its
//! main window (or the unlock window, while the store is still locked).

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures_util::StreamExt as _;
use gpui::{App, Global, WindowHandle};
use zmail_security::mailto::{MailtoDraft, parse_mailto};

use crate::WorkspaceView;

/// What comes through [`url_channel`].
enum Incoming {
    /// A link to open.
    Url(String),
    /// Come to the front.
    BringForward,
}

/// Hands links to the app; cheap to clone and usable from any thread.
#[derive(Clone)]
pub struct UrlSender(UnboundedSender<Incoming>);

impl UrlSender {
    /// Queues `url` for the app. `false` once the app has quit.
    pub fn send(&self, url: String) -> bool {
        self.0.unbounded_send(Incoming::Url(url)).is_ok()
    }

    /// Asks the app to bring its window to the front, for a second launch
    /// with no link (#640). `false` once the app has quit.
    pub fn bring_forward(&self) -> bool {
        self.0.unbounded_send(Incoming::BringForward).is_ok()
    }
}

/// The app's end of [`url_channel`], given to [`crate::run_unlocking`].
pub struct UrlReceiver {
    sender: UrlSender,
    receiver: UnboundedReceiver<Incoming>,
}

impl UrlReceiver {
    /// A sender into this channel.
    pub fn sender(&self) -> UrlSender {
        self.sender.clone()
    }
}

/// A channel of links for the app to open: the sender for whatever
/// receives them (a second launch), the receiver for
/// [`crate::run_unlocking`].
pub fn url_channel() -> (UrlSender, UrlReceiver) {
    let (sender, receiver) = unbounded();
    let sender = UrlSender(sender);
    (sender.clone(), UrlReceiver { sender, receiver })
}

/// The links waiting for the main window, and that window once it opens.
#[derive(Default)]
pub(crate) struct OpenUrlInbox {
    window: Option<WindowHandle<WorkspaceView>>,
    held: Vec<MailtoDraft>,
    /// Whether the held links have waited for an account: they then also
    /// wait for the setup that adds it to finish.
    waited_for_account: bool,
}

impl Global for OpenUrlInbox {}

impl OpenUrlInbox {
    /// The drafts still waiting, for tests.
    #[cfg(test)]
    pub(crate) fn held(cx: &App) -> Vec<MailtoDraft> {
        cx.try_global::<Self>()
            .map(|inbox| inbox.held.clone())
            .unwrap_or_default()
    }
}

/// Registers the system's open-URL event on `app`, before it runs (macOS
/// can send a link while the app is still launching).
pub(crate) fn register(app: &gpui::Application, urls: &UrlReceiver) {
    let sender = urls.sender();
    app.on_open_urls(move |urls| {
        for url in urls {
            sender.send(url);
        }
    });
}

/// Opens each link `urls` brings from now on.
pub(crate) fn listen(urls: UrlReceiver, cx: &mut App) {
    let UrlReceiver {
        mut receiver,
        sender,
    } = urls;
    cx.spawn(async move |cx| {
        // Keeps the channel open while the app runs, whoever else holds a
        // sender.
        let _sender = sender;
        while let Some(incoming) = receiver.next().await {
            cx.update(|cx| match incoming {
                Incoming::Url(url) => receive(&url, cx),
                Incoming::BringForward => bring_forward(cx),
            });
        }
    })
    .detach();
}

/// A link for the app: a new message from it, now or once the main window
/// opens. Anything but a `mailto:` link the parser accepts is dropped.
pub(crate) fn receive(url: &str, cx: &mut App) {
    let Some(draft) = parse_mailto(url) else {
        eprintln!("zmail: ignoring a link that is not a valid mailto: link");
        return;
    };
    cx.default_global::<OpenUrlInbox>().held.push(draft);
    // Outside whatever window is being updated now (the main window
    // can't be updated from inside its own update).
    cx.defer(|cx| deliver(true, cx));
}

/// The main window is open: the links that waited open in it, and later
/// ones too.
pub(crate) fn attach(window: WindowHandle<WorkspaceView>, cx: &mut App) {
    cx.default_global::<OpenUrlInbox>().window = Some(window);
    cx.defer(|cx| deliver(true, cx));
}

/// Whether links are waiting for the main window or an account.
pub(crate) fn has_waiting(cx: &App) -> bool {
    cx.try_global::<OpenUrlInbox>()
        .is_some_and(|inbox| !inbox.held.is_empty())
}

/// Opens the links that waited, if they can open now: the main window
/// has re-read the store (an account may have been added), or an account
/// setup has finished.
pub(crate) fn deliver_waiting(cx: &mut App) {
    deliver(false, cx);
}

/// Opens the waiting links in the main window, if it is open and has an
/// account to write from. Without one (still unlocking, closed, or no
/// account yet) they keep waiting; `announce` says so on the account
/// setup, for links that have just come.
fn deliver(announce: bool, cx: &mut App) {
    let inbox = cx.default_global::<OpenUrlInbox>();
    let Some(window) = inbox.window else {
        return;
    };
    if inbox.held.is_empty() {
        return;
    }
    let held = std::mem::take(&mut inbox.held);
    let waited_for_account = inbox.waited_for_account;
    let pending = held.clone();
    let opened = window.update(cx, |view, window, cx| {
        if let Some(waits) = view.mailto_waits(waited_for_account, cx) {
            if announce {
                view.say_mailto_waits(cx);
            }
            return Err((held, waits));
        }
        for draft in held {
            view.compose_mailto(draft, window, cx);
        }
        Ok(())
    });
    match opened {
        // From another app: bring Zmail forward with the new message.
        Ok(Ok(())) => {
            cx.default_global::<OpenUrlInbox>().waited_for_account = false;
            cx.activate(true);
        }
        Ok(Err((held, waits))) => {
            let inbox = cx.default_global::<OpenUrlInbox>();
            // Before any that came meanwhile, in the order they came.
            let later = std::mem::replace(&mut inbox.held, held);
            inbox.held.extend(later);
            inbox.waited_for_account |= waits == MailtoWait::Account;
            if announce {
                cx.activate(true);
            }
        }
        Err(_) => {
            let inbox = cx.default_global::<OpenUrlInbox>();
            inbox.window = None;
            inbox.held = pending;
        }
    }
}

/// Why a `mailto:` link can't open yet in a main window that is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MailtoWait {
    /// There is no account to write from.
    Account,
    /// The first account is being set up; a compose window would cover
    /// the setup's last steps.
    Setup,
}

/// A second launch with no link (#640): the app and its main window come
/// to the front, or, while the store is still locked, the window that
/// unlocks it. Through GPUI alone: no system calls of Zmail's own.
fn bring_forward(cx: &mut App) {
    cx.activate(true);
    let main = cx
        .try_global::<OpenUrlInbox>()
        .and_then(|inbox| inbox.window)
        .map(gpui::AnyWindowHandle::from);
    let windows = cx.windows();
    let target = main
        .filter(|main| {
            windows
                .iter()
                .any(|window| window.window_id() == main.window_id())
        })
        .or_else(|| windows.first().copied());
    if let Some(target) = target {
        let _ = target.update(cx, |_, window, _| window.activate_window());
    }
}

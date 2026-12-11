//! Unix termination signals quit the app **the same way ⌘Q does**.
//!
//! Rune already turns ⌘Q, the Dock's Quit, logout and shutdown into its quit hooks
//! (`on_quit` → `flush_on_exit`: scan caches, window geometry, the clean-exit marker). A
//! signal, `kill`, Ctrl-C in the terminal that launched it, a closed terminal, launchd
//! stopping a job, used to end the process without them, so the next launch offered a
//! "the last session ended without closing normally" bug report for a perfectly ordinary
//! exit. Now the first `SIGTERM`/`SIGINT`/`SIGHUP` requests a normal quit; a second one
//! (the user insisting while the quit is somehow stuck) exits at once, and that run is then
//! *correctly* reported as unclean.
#![forbid(unsafe_code)]

use std::sync::OnceLock;

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

/// The app-level quit action, set once the app (and its quit hooks) exist.
/// Until then a termination signal has nothing to quit, so [`spawn`] exits
/// cleanly rather than letting the signal kill the process.
static QUIT: OnceLock<Box<dyn Fn(i32) + Send + Sync>> = OnceLock::new();

/// The signals that mean "please quit".
pub(crate) const QUIT_SIGNALS: [i32; 3] = [SIGTERM, SIGINT, SIGHUP];

/// What the n-th (1-based) quit signal does.
#[derive(Debug, PartialEq)]
pub(crate) enum Action {
    /// Ask the app to quit normally (runs the quit hooks).
    Quit,
    /// Exit immediately with the conventional `128 + signal` status.
    Exit(i32),
}

pub(crate) fn action(nth: usize, signal: i32) -> Action {
    if nth <= 1 {
        Action::Quit
    } else {
        Action::Exit(128 + signal)
    }
}

/// Wire the app-level quit action (⌘Q-equivalent), once the app and its quit
/// hooks exist. A quit signal that arrives before this is set (during startup,
/// before the window is built) is handled by [`spawn`]'s clean-exit fallback.
pub(crate) fn set_quit(quit: impl Fn(i32) + Send + Sync + 'static) {
    if QUIT.set(Box::new(quit)).is_err() {
        tracing::warn!("quit action already set");
    }
}

/// Listen for [`QUIT_SIGNALS`] on a background thread. Spawn this EARLY in
/// startup, before the heavy app construction, so the handler is registered
/// before a termination signal can arrive: otherwise an early SIGTERM is the
/// process's default kill (status -15), which the next launch would report as
/// an unclean exit.
///
/// The first quit signal runs the app's quit action once [`set_quit`] has wired
/// it ([`crate::App`]'s quit, so the quit hooks run). A signal that arrives
/// before then has nothing to flush, so it marks the session clean and exits 0
/// rather than dying by the signal. A second signal exits at once (`128 + sig`).
pub(crate) fn spawn() {
    let mut signals = match Signals::new(QUIT_SIGNALS) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("signal handling unavailable: {e}");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("quit-signals".into())
        .spawn(move || {
            for (i, sig) in signals.forever().enumerate() {
                match action(i + 1, sig) {
                    Action::Quit => match QUIT.get() {
                        Some(quit) => {
                            tracing::info!(signal = sig, "quit requested by signal");
                            quit(sig);
                        }
                        None => {
                            tracing::info!(
                                signal = sig,
                                "quit signal during startup; exiting cleanly"
                            );
                            crate::logging::end_session();
                            std::process::exit(0);
                        }
                    },
                    Action::Exit(code) => {
                        tracing::warn!(signal = sig, "second quit signal; exiting now");
                        std::process::exit(code);
                    }
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("signal thread failed to start: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_signal_quits_normally_and_a_second_exits_at_once() {
        assert_eq!(action(1, SIGTERM), Action::Quit);
        assert_eq!(action(2, SIGTERM), Action::Exit(128 + SIGTERM));
        assert_eq!(
            action(3, SIGINT),
            Action::Exit(130),
            "Ctrl-C twice → status 130"
        );
    }

    #[test]
    fn a_real_signal_reaches_the_quit_callback() {
        let (tx, rx) = std::sync::mpsc::channel();
        // `mpsc::Sender` is !Sync; `set_quit` wants Send + Sync (the real quit
        // action is), so share the sender through a Mutex for this test.
        let tx = std::sync::Mutex::new(tx);
        set_quit(move |sig| {
            let _ = tx.lock().expect("tx mutex").send(sig);
        });
        spawn();
        // SIGHUP: caught by our handler (registered above), so the test process survives.
        signal_hook::low_level::raise(SIGHUP).expect("raise");
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("quit callback ran");
        assert_eq!(got, SIGHUP);
    }
}

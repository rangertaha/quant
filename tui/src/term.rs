//! Terminal preconditions.
//!
//! Every full-screen entry point takes over the terminal, and the libraries that
//! do the taking over are not gentle about its absence: `ratatui::init()`
//! *panics* when stdout is not a tty, so `quantui | less` or a run from a CI job
//! ends in a backtrace pointing at ratatui's internals rather than at the actual
//! mistake. Check first, and fail with a sentence the operator can act on.

use std::io::IsTerminal;

use crate::client::{Error, Result};

/// Refuse to start a full-screen UI unless there is a real terminal to draw on.
///
/// Both ends matter: stdout is where the frames go, and stdin is where the keys
/// come from — a piped stdin would leave the UI drawn but unresponsive to every
/// keystroke, including the one that quits it.
pub fn require_terminal(what: &str) -> Result<()> {
    if !std::io::stdout().is_terminal() {
        return Err(Error::Other(anyhow::anyhow!(
            "{what} needs an interactive terminal: stdout is not a tty \
             (it is redirected or piped). Run it directly in a terminal."
        )));
    }
    if !std::io::stdin().is_terminal() {
        return Err(Error::Other(anyhow::anyhow!(
            "{what} needs an interactive terminal: stdin is not a tty, so it \
             could not read the keystroke that quits it."
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under `cargo test` the harness captures stdout, so this exercises the
    /// refusal path — which is the one that used to be a panic.
    #[test]
    fn a_captured_stdout_is_refused_by_name() {
        if std::io::stdout().is_terminal() {
            return; // Running with --nocapture on a real tty; nothing to assert.
        }
        let err = require_terminal("the console").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("the console"), "names the caller: {msg}");
        assert!(msg.contains("terminal"), "explains the cause: {msg}");
    }
}

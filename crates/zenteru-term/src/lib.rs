//! The platform-independent core of zenteru (everything but rendering and
//! windowing): escape-sequence parsing, the zenkaku-aware terminal grid,
//! pty spawning, key encoding and the plugin API server. No dependencies
//! beyond zenteru-text.

pub mod api;
pub mod base64;
pub mod cell;
pub mod input;
pub mod json;
pub mod lineref;
pub mod parser;
pub mod pty;
pub mod session;
pub mod term;

/// "The main loop has something to look at", called from the thread that
/// noticed: a session's reader (output, the shell's end) or an API
/// connection (a request). It must be cheap and safe to call at any time.
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

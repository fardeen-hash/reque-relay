//! App core (no UI): address check, tRPC client, saved sign-in, socket relay and the controller the UI calls.
pub mod address;
pub mod api;
pub mod controller;
pub mod relay;
pub mod store;

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// The typed ReQue address is not usable.
    Address,
    /// Server could not be reached (offline, wrong address, TLS).
    Unreachable,
    /// The server answered with an error; `message` is the server's own text.
    Server,
    /// Needs a fresh sign-in (nothing held in memory).
    NeedsSignIn,
    /// Disk / Windows data-protection problem.
    Storage,
    /// Anything else (bad input, no relay yet ...).
    Other,
}

/// What the UI shows: plain English, never a stack trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreError {
    pub kind: ErrorKind,
    pub message: String,
}

impl CoreError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CoreError {}

pub type CoreResult<T> = Result<T, CoreError>;

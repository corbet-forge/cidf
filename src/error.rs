//! The one error type. Every answer a program must act on is its own variant: "not supported on this kind of forge yet" is
//! typed, never a guess and never another forge's shape.
use crate::Kind;
use std::fmt;

/// Why an exchange gave no answer, read from the client's error, never from its text. A program decides on this (retry
/// a timeout, stop at a certificate); the words of the failure stay in [`Error::Transport`]'s `detail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportKind {
    /// A time limit passed, or the socket gave up waiting.
    Timeout,
    /// The connection was not made: the address is refused or unreachable, the proxy failed, the resolver found no address.
    Connect,
    /// The exchange broke on the socket or the resolver: a reset, a connection closed early, a body that stopped short,
    /// a lookup that failed (the standard resolver gives that failure no kind of its own).
    Reset,
    /// TLS refused the peer: an untrusted or invalid certificate, or a failed handshake. Trying again does not help.
    Certificate,
    /// A limit of the client was passed: the body or the header is too large, or there were too many redirects.
    Limit,
    /// Any other failure: a request that cannot be sent, a protocol error, a failure with no kind of its own.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The operation is part of the model, but the driver for this kind of forge does not do it yet.
    NotSupported { kind: Kind, operation: &'static str },
    /// The kind of forge at the address could not be told; the program's settings must name it.
    UnknownKind { address: String },
    /// The address (of a forge or a remote) cannot be read.
    Address(String),
    /// The forge did not accept the credential (HTTP 401): sign in again. The forge's own message (its JSON
    /// `message`, else the start of the body; empty when it sent none), which often says why (expired, revoked,
    /// a missing scope).
    Unauthorized(String),
    /// The credential is accepted but lacks the right (HTTP 403); the forge's message.
    Forbidden(String),
    /// The forge's request limit is spent; `reset` is the Unix second it refills, when the forge says.
    RateLimited { reset: Option<u64> },
    /// Any other answer the operation does not expect: the status and the start of the body.
    Status { status: u16, body: String },
    /// The forge could not be reached, or the transfer broke: what kind of failure it was, and the client's own words.
    Transport { kind: TransportKind, detail: String },
    /// The forge answered, but the answer could not be read.
    Answer(String),
    /// The credential store failed.
    Store(String),
    /// A [`crate::RepoLock`] is held by another holder (its name) since the Unix second `since`.
    Locked { holder: String, since: u64 },
    /// A [`crate::RepoLock`] cannot work on this forge: it does not store tag messages, so a lock read back
    /// carries no holder (the forge or repository, when known). The tag the failed take made was deleted.
    LockUnsupported(String),
    /// A value an operation does not take (a setting that is not one, a value of the wrong type); nothing was sent.
    Invalid(String),
    /// A read-only transport ([`crate::http::ReadOnly`]) was asked to send something other than a read; nothing was sent.
    ReadOnly { method: &'static str },
    /// The sign-in failed (not a refusal of a renewal: see [`crate::Renewal`]).
    SignIn(String),
    /// A rule of the release flow refused the operation (a public release is final, a draft holds foreign bytes, a
    /// file cannot be an asset); the message says which.
    Refused(String),
    /// A write was refused as a conflict: the call's own read-to-write window moved, the caller's `expected`
    /// version of a path did not match what the fresh read found, the forge refused the write (on GitHub a 422
    /// can also mean another refusal, such as an invalid name; on Forgejo a 409 or 422 of the batch commit), or
    /// a tag `create_tag` asked for already exists (so [`crate::RepoLock::take`] can tell a held lock from any
    /// other refusal). Nothing was forced and, for the first two and the last, nothing was written.
    Conflict(String),
    /// An update of a file whose mode the forge's write cannot keep (Forgejo's batch `POST /contents` carries no
    /// mode, so a file that is not `100644` cannot be updated without losing its mode); nothing was written.
    /// Deleting such a file is allowed.
    FileMode { path: String, mode: String },
    /// A URL taken from an answer points off the forge's API origin; nothing was sent to it.
    OffOrigin { url: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotSupported { kind, operation } => {
                write!(
                    f,
                    "{operation} is not supported on {} forges yet",
                    kind.name()
                )
            }
            Error::UnknownKind { address } => write!(
                f,
                "cannot tell what kind of forge {address} is; name its kind in the settings"
            ),
            Error::Address(a) => write!(f, "cannot read the address {a}"),
            Error::Unauthorized(m) if m.trim().is_empty() => {
                write!(f, "the forge did not accept the credential: sign in again")
            }
            Error::Unauthorized(m) => {
                write!(
                    f,
                    "the forge did not accept the credential ({}): sign in again",
                    m.trim()
                )
            }
            Error::Forbidden(m) => write!(f, "the forge refused: {m}"),
            Error::RateLimited { reset: Some(r) } => write!(
                f,
                "the forge's request limit is spent until {r} (Unix time)"
            ),
            Error::RateLimited { reset: None } => write!(f, "the forge's request limit is spent"),
            Error::Status { status, body } => write!(f, "the forge answered {status}: {body}"),
            Error::Transport { detail, .. } => {
                write!(f, "the forge could not be reached: {detail}")
            }
            Error::Answer(m) => write!(f, "the forge's answer could not be read: {m}"),
            Error::Store(m) => write!(f, "the credential store failed: {m}"),
            Error::Invalid(m) => write!(f, "not accepted: {m}"),
            Error::ReadOnly { method } => {
                write!(f, "refused: a read-only transport does not send {method}")
            }
            Error::SignIn(m) => write!(f, "the sign-in failed: {m}"),
            Error::Refused(m) => f.write_str(m),
            Error::Conflict(m) => {
                write!(f, "the forge refused the write as a conflict: {m}")
            }
            Error::FileMode { path, mode } => {
                write!(
                    f,
                    "the forge cannot keep mode {mode} of {path} on an update"
                )
            }
            Error::OffOrigin { url } => {
                write!(
                    f,
                    "a URL taken from an answer points off the forge's API origin ({url}); nothing was sent to it"
                )
            }
            Error::Locked { holder, since } => {
                write!(
                    f,
                    "in use by {holder} since Unix second {since}; try again when it is done"
                )
            }
            Error::LockUnsupported(detail) if detail.trim().is_empty() => {
                write!(f, "this forge does not store tag messages: no lock here")
            }
            Error::LockUnsupported(detail) => write!(
                f,
                "this forge does not store tag messages: no lock here ({})",
                detail.trim()
            ),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

//! `cidf`: one model of a git forge for a program run by a person with their own credential.
//!
//! * [`detect`] tells the kind of forge from its address (a setting overrides it); [`Forge`] holds the kind and the
//!   address and gives the web links (commit, file, pull request) without the network; [`parse_remote`] reads a git remote.
//! * [`connect`] gives the [`Api`] of a forge: who am I, the repositories I can read, files, pull requests, commit
//!   statuses, release files. An operation a kind of forge's driver does not do yet answers [`Error::NotSupported`].
//! * [`SignIn`] is a person's sign-in (PKCE to a loopback address); [`Session`] keeps it in a [`CredentialStore`] and
//!   renews it quietly.
//! * [`administer`] gives the [`Admin`] of a Forgejo or Gitea forge: the organizations, the repository search, one
//!   repository in full, whether it moved, the contents of a path, whether a commit exists ([`Manage`] is its steps).
//! * [`draft::Draft`] is the draft release of one commit: files added and checked by size, read back, published under
//!   the public tag or discarded; [`http::Retry`] repeats an exchange that broke on the way.
//! * [`RepoLock`] lets one holder at a time write to a repository (test suites sharing a test repository).
//! * [`http::Http`] is the transport; [`http::Client`] the in-process one (default `blocking` feature).
//!
//! ## Face and steps
//!
//! Every operation also exists as pure steps: [`face`] returns a [`Face`] whose methods give a [`Step`], the request to
//! send and how to read the answer. [`drive`] sends each request with any [`http::Http`] and returns the final result;
//! [`connect`] is that same loop over the blocking client, as [`Blocking`] (a face plus an `Http`). The default
//! `blocking` feature enables `ureq` and `rustls` for [`http::Client`], [`http::Settings`], [`http::Roots`] and
//! [`http::Redirects`]. Without it, the model, the face and the steps still build for `wasm32-unknown-unknown`: a
//! browser or a Cloudflare Worker drives a step by sending the `Step::Send` request with its own fetch, building a
//! `Response`, passing it to the closure and repeating until `Step::Done` holds the result.
//!
//! | Operation | Forgejo / Gitea | GitHub | GitLab | Bitbucket |
//! |---|---|---|---|---|
//! | kind from the address, web links | yes | yes | yes | yes |
//! | sign-in, renewal | yes | not yet | not yet | not yet |
//! | who am I, repositories, files, pull requests read, statuses read, release files | yes | yes | yes | not yet |
//! | branches, resolve, tree, history, one commit, committing files | yes | yes | yes | not yet |
//! | open a pull request, set a status | yes | not yet | not yet | not yet |
//! | read an issue, list its comments, write a comment | yes | not yet | not yet | not yet |
//! | workflow runs, their jobs and logs; dispatch a workflow; cancel a run | yes | not yet | not yet | not yet |
//! | Git LFS objects (download, upload) | yes | yes | yes | yes |
pub mod actions;
pub mod api;
mod base64;
mod bitbucket;
pub mod credential;
pub mod draft;
mod error;
pub mod face;
pub mod forge;
mod forgejo;
mod forgejo_actions;
mod forgejo_manage;
mod forgejo_repos;
mod github;
mod gitlab;
pub mod http;
pub mod lfs;
mod lock;
pub mod manage;
pub mod manage_objects;
pub mod manage_org;
pub mod manage_repos;
pub mod model;
mod rest;
pub mod signin;
pub mod step;
#[cfg(feature = "testing")]
pub mod testing;
#[cfg(feature = "testing")]
mod testing_actions;
#[cfg(feature = "testing")]
mod testing_global;
#[cfg(feature = "testing")]
mod testing_objects;
#[cfg(feature = "testing")]
mod testing_org;
#[cfg(feature = "testing")]
mod testing_repos;
#[cfg(feature = "testing")]
pub mod testing_server;
pub mod url;

pub use actions::{Job, NewDispatch, Run, RunFilter, RunStatus};
pub use api::{connect, Api, Blocking, Token};
pub use credential::{CredentialStore, Session};
pub use error::{Error, Result, TransportKind};
pub use face::{face, Face};
pub use forge::{detect, known, parse_remote, Forge, Kind, Remote};
pub use lfs::{parse_pointer, Pointer};
pub use lock::RepoLock;
pub use manage::{
    administer, manage, Admin, BranchProtection, Contents, Entry, EntryKind, Manage,
    OAuth2Application, Organization, Probe, RepositoryView, SystemHook, SystemHookConfig,
};
pub use manage_objects::{
    BranchProtectionEdit, DeployKey, HookConfig, HookEdit, NewBranchProtection, NewDeployKey,
    NewHook, RepositoryHook,
};
pub use manage_org::{Team, TeamEdit};
pub use manage_repos::{
    edit, editor, Edit, Editor, NewOAuth2Application, NewRepository, NewSystemHook,
    OAuth2ApplicationEdit, OrganizationEdit, RepositoryEdit, StatusChecksEdit, SystemHookEdit,
};
pub use model::*;
pub use signin::{renew, Refused, Renewal, SignIn, Tokens};
pub use step::{drive, Step};

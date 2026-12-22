//! What the REST drivers share: the credential header, the reading of an answer into the error model, and paging.
use crate::api::Token;
use crate::forge::Forge;
use crate::http::{Method, Request, Response};
use crate::model::{Page, PageRequest};
use crate::{Error, Result};
use serde_json::Value;

#[derive(Clone)]
pub(crate) struct Rest {
    pub forge: Forge,
    pub api: String,
    token: Option<Token>,
    headers: &'static [(&'static str, &'static str)],
    /// Send the credential as Basic (a Bitbucket app password, `user:app-password`) instead of Bearer.
    basic: bool,
}

impl Rest {
    pub fn new(
        forge: Forge,
        token: Option<Token>,
        headers: &'static [(&'static str, &'static str)],
    ) -> Self {
        let api = forge.api_base();
        Self {
            forge,
            api,
            token,
            headers,
            basic: false,
        }
    }

    /// A driver whose credential is `user:app-password`, not a bearer token (Bitbucket): the same forge, api root and
    /// headers, but the token is sent as a Basic header. See [`Rest::to`].
    pub fn basic(mut self) -> Self {
        self.basic = true;
        self
    }

    /// The request for one exchange with the interface; `path` starts with `/` below the interface's root.
    pub fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        accept: Option<&str>,
    ) -> Request {
        let request = self.to(method, &format!("{}{path}", self.api), accept);
        match body {
            Some(b) => request.json(b),
            None => request,
        }
    }

    /// The request for one exchange with an absolute address on the forge: the same headers and credential, no body.
    pub fn to(&self, method: Method, url: &str, accept: Option<&str>) -> Request {
        let mut request = Request::new(method, url);
        for (k, v) in self.headers {
            if !(accept.is_some() && k.eq_ignore_ascii_case("accept")) {
                request = request.header(k, *v);
            }
        }
        if let Some(a) = accept {
            request = request.header("Accept", a);
        }
        if let Some(t) = &self.token {
            // `Authorization` is a secret header (never in Debug); the Basic form is `user:app-password` base64'd.
            if self.basic {
                request = request.header(
                    "Authorization",
                    format!("Basic {}", crate::url::base64(t.expose().as_bytes())),
                );
            } else {
                request = request.header("Authorization", format!("Bearer {}", t.expose()));
            }
        }
        request
    }

    pub fn get(&self, path: &str) -> Request {
        self.send(Method::Get, path, None, None)
    }

    /// The sign-in this client sends, for the interfaces that take it in another shape (Git LFS).
    pub(crate) fn token(&self) -> Option<&Token> {
        self.token.as_ref()
    }
}

/// The words a forge gave for a refused exchange: a `message`, Bitbucket's nested `error.message`, or the body.
pub(crate) fn message(answer: &Response) -> String {
    answer.message()
}

/// Whether an answer's text says, case-insensitively, that something already exists ("already exists").
pub(crate) fn says_already_exists(answer: &Response) -> bool {
    String::from_utf8_lossy(&answer.body)
        .to_lowercase()
        .contains("already exists")
}

/// Whether an answer's text says, case-insensitively, that something does not exist ("does not exist").
pub(crate) fn says_does_not_exist(answer: &Response) -> bool {
    String::from_utf8_lossy(&answer.body)
        .to_lowercase()
        .contains("does not exist")
}

/// The answer's error, for a status the operation does not accept.
pub(crate) fn failure(answer: &Response) -> Error {
    let message = || answer.message();
    let exhausted = answer.header("x-ratelimit-remaining") == Some("0");
    match answer.status {
        429 => Error::RateLimited {
            reset: answer
                .header("x-ratelimit-reset")
                .and_then(|r| r.parse().ok()),
        },
        403 if exhausted => Error::RateLimited {
            reset: answer
                .header("x-ratelimit-reset")
                .and_then(|r| r.parse().ok()),
        },
        401 => Error::Unauthorized(message()),
        403 => Error::Forbidden(message()),
        status => Error::Status {
            status,
            body: message(),
        },
    }
}

/// The JSON of a successful answer (`ok` lists the statuses that mean success).
pub(crate) fn json(answer: Response, ok: &[u16]) -> Result<Value> {
    if ok.contains(&answer.status) {
        answer.json()
    } else {
        Err(failure(&answer))
    }
}

/// The JSON of an answer where 404 means "there is none".
pub(crate) fn optional(answer: Response) -> Result<Option<Value>> {
    match answer.status {
        200 => answer.json().map(Some),
        404 => Ok(None),
        _ => Err(failure(&answer)),
    }
}

/// A listing's page: the items read by `item`, and whether a next page exists (the `Link` header's `next`; without a
/// `Link` header, a full page means there may be more).
pub(crate) fn page<T>(
    answer: Response,
    asked: PageRequest,
    item: impl Fn(&Value) -> Result<T>,
) -> Result<Page<T>> {
    page_of(answer, asked, None, item)
}

/// The same for a listing the forge wraps in an object (`{"ok": true, "data": [...]}`): `unwrap` names the key that
/// holds the list.
pub(crate) fn page_of<T>(
    answer: Response,
    asked: PageRequest,
    unwrap: Option<&str>,
    item: impl Fn(&Value) -> Result<T>,
) -> Result<Page<T>> {
    let has_link = answer.header("link").is_some();
    let more = answer.next_link().is_some();
    let value = json(answer, &[200])?;
    let list = match unwrap {
        Some(key) => value
            .get(key)
            .ok_or_else(|| Error::Answer(format!("a listing without {key}")))?,
        None => &value,
    };
    let items = list
        .as_array()
        .ok_or_else(|| Error::Answer("a listing that is not a list".into()))?
        .iter()
        .map(item)
        .collect::<Result<Vec<T>>>()?;
    let full = items.len() as u32 >= asked.per_page && asked.per_page > 0;
    let next = (more || (!has_link && full)).then_some(PageRequest {
        page: asked.page + 1,
        per_page: asked.per_page,
    });
    Ok(Page { items, next })
}

pub(crate) fn text(v: &Value, key: &str) -> Result<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::Answer(format!("no {key}")))
}

pub(crate) fn text_or_empty(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn number(v: &Value, key: &str) -> Result<u64> {
    v.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::Answer(format!("no {key}")))
}

pub(crate) fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Bitbucket's paging envelope: `values` for the page, `next` (a whole URL) for more.
pub(crate) fn paged_values(value: &Value) -> Result<Vec<Value>> {
    value
        .get("values")
        .and_then(Value::as_array)
        .map(|list| list.to_vec())
        .ok_or_else(|| Error::Answer("a listing without values".into()))
}

/// The whole-URL `next` of a Bitbucket page, if any.
pub(crate) fn page_next(value: &Value) -> Option<String> {
    value
        .get("next")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Whether `url` is on the same origin as `base` (scheme, host case-insensitively, and effective port): the
/// check a whole-URL `next` from an answer must pass before the credential is sent to it. Off that origin (or
/// unreadable as an origin) is [`Error::OffOrigin`], and nothing was sent.
pub(crate) fn same_origin(url: &str, base: &str) -> Result<()> {
    if crate::url::origin(url).is_some() && crate::url::origin(url) == crate::url::origin(base) {
        Ok(())
    } else {
        Err(Error::OffOrigin {
            url: url.to_owned(),
        })
    }
}

/// `owner/name` encoded for a path below a listing's root.
pub(crate) fn repo_path(repo: &crate::model::RepoId) -> String {
    format!(
        "{}/{}",
        crate::url::encode(&repo.owner),
        crate::url::encode(&repo.name)
    )
}

// ----- Shapes Forgejo and GitHub share (they agree on these names) -----

use crate::model::{Asset, Permission, PullSide, PullState, RepoId, Repository, User};

pub(crate) fn user(v: &Value, name_key: &str) -> Result<User> {
    let opt = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(User {
        login: text(v, "login")?,
        id: number(v, "id")?,
        name: opt(name_key),
        email: opt("email"),
    })
}

pub(crate) fn repository(v: &Value) -> Result<Repository> {
    let p = &v["permissions"];
    let permission = Permission {
        read: flag(p, "pull"),
        write: flag(p, "push"),
        admin: flag(p, "admin"),
    };
    Ok(Repository {
        id: RepoId::parse(&text(v, "full_name")?)?,
        private: flag(v, "private"),
        archived: flag(v, "archived"),
        // GitHub has no such field: a repository without a default branch's commits is reported by its size 0.
        empty: v
            .get("empty")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| v.get("size").and_then(Value::as_u64) == Some(0)),
        default_branch: text_or_empty(v, "default_branch"),
        description: text_or_empty(v, "description"),
        web_url: text(v, "html_url")?,
        clone_url: text(v, "clone_url")?,
        permission,
    })
}

fn side(v: &Value) -> Result<PullSide> {
    let repo = v
        .get("repo")
        .and_then(|r| r.get("full_name"))
        .and_then(Value::as_str)
        .map(RepoId::parse)
        .transpose()?;
    Ok(PullSide {
        branch: text(v, "ref")?,
        sha: text(v, "sha")?,
        repo,
    })
}

pub(crate) fn pull(v: &Value) -> Result<crate::model::PullRequest> {
    let merged = flag(v, "merged") || v.get("merged_at").is_some_and(|m| !m.is_null());
    let state = match (text(v, "state")?.as_str(), merged) {
        (_, true) => PullState::Merged,
        ("open", _) => PullState::Open,
        _ => PullState::Closed,
    };
    let title = text(v, "title")?;
    // Forgejo marks a draft by the title's "WIP:" prefix where its answer has no `draft` field.
    let draft = v
        .get("draft")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| title.starts_with("WIP:") || title.starts_with("[WIP]"));
    Ok(crate::model::PullRequest {
        number: number(v, "number")?,
        body: text_or_empty(v, "body"),
        title,
        state,
        draft,
        author: v["user"]["login"].as_str().unwrap_or_default().to_owned(),
        head: side(&v["head"])?,
        base: side(&v["base"])?,
        web_url: text(v, "html_url")?,
    })
}

/// The status of a commit; Forgejo names the state `status`, GitHub `state`.
pub(crate) fn status(v: &Value) -> Result<crate::model::CommitStatus> {
    let state = v
        .get("state")
        .or_else(|| v.get("status"))
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Answer("no state".into()))?;
    let context = text_or_empty(v, "context");
    Ok(crate::model::CommitStatus {
        id: v.get("id").and_then(Value::as_i64),
        state: crate::model::StatusState::parse(state, &context)?,
        context,
        description: text_or_empty(v, "description"),
        target_url: v
            .get("target_url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        created: text_or_empty(v, "created_at"),
    })
}

/// The file `name` of a release answer.
pub(crate) fn asset(release: &Value, name: &str) -> Result<Option<Asset>> {
    let tag = text(release, "tag_name")?;
    let Some(list) = release.get("assets").and_then(Value::as_array) else {
        return Ok(None);
    };
    list.iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(name))
        .map(|a| {
            Ok(Asset {
                name: name.to_owned(),
                tag: tag.clone(),
                size: number(a, "size")?,
                download_url: text(a, "browser_download_url")?,
            })
        })
        .transpose()
}

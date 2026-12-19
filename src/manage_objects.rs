//! The repository objects a declared state holds beyond its settings: its webhooks, its deploy keys and its branch
//! protections (`/repos/{owner}/{name}/hooks`, `/keys` and `/branch_protections`). The reads are on
//! [`Manage`](crate::Manage), the writes on [`Edit`](crate::Edit); the bodies carry no visibility field (there is
//! nothing here to make public or private).
use crate::{Error, Result};
use serde::Serialize;
use serde_json::{json, Value};

/// A repository webhook, as far as a program that keeps the declared set reads it: its id (for an edit or a deletion),
/// its type, whether it is active, the events it listens to, the branch filter, and the url and content type of its
/// config. The secret is never read back (the forge does not return it), so it is not here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryHook {
    pub id: u64,
    pub kind: String,
    pub active: bool,
    pub events: Vec<String>,
    pub branch_filter: String,
    pub url: String,
    /// `None` when the forge's config states no content type.
    pub content_type: Option<String>,
}

impl RepositoryHook {
    pub(crate) fn read(v: &Value) -> Result<Self> {
        let text = |key: &str| v.get(key).and_then(Value::as_str);
        let config = v.get("config");
        Ok(Self {
            id: v
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| Error::Answer("a hook without an id".into()))?,
            kind: text("type").unwrap_or_default().to_owned(),
            active: v.get("active").and_then(Value::as_bool).unwrap_or(false),
            events: v
                .get("events")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect(),
            branch_filter: text("branch_filter").unwrap_or_default().to_owned(),
            url: config
                .and_then(|c| c.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            content_type: config
                .and_then(|c| c.get("content_type"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }
}

/// A webhook to create: the whole body (`type` included; an edit has no `type`, the forge cannot change it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewHook {
    #[serde(rename = "type")]
    pub kind: String,
    pub active: bool,
    pub events: Vec<String>,
    pub branch_filter: String,
    pub config: HookConfig,
}

/// The config of a webhook body.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct HookConfig {
    pub url: String,
    pub content_type: String,
    pub secret: String,
}

/// The secret never reaches a log line: it is shown as `<hidden>`.
impl std::fmt::Debug for HookConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookConfig")
            .field("url", &self.url)
            .field("content_type", &self.content_type)
            .field("secret", &"<hidden>")
            .finish()
    }
}

impl NewHook {
    /// The JSON the forge receives.
    pub fn body(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// A webhook edit: everything of [`NewHook`] but the type (the forge cannot change a hook's type; replacing it is a
/// deletion and a creation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookEdit {
    pub active: bool,
    pub events: Vec<String>,
    pub branch_filter: String,
    pub config: HookConfig,
}

impl HookEdit {
    /// The JSON the forge receives.
    pub fn body(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// A deploy key of a repository, as the forge lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployKey {
    pub id: u64,
    pub title: String,
    pub key: String,
    pub read_only: bool,
}

impl DeployKey {
    pub(crate) fn read(v: &Value) -> Result<Self> {
        Ok(Self {
            id: v
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| Error::Answer("a deploy key without an id".into()))?,
            title: v
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            key: v
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            read_only: v.get("read_only").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

/// A deploy key to create. The forge cannot edit one: a changed title or read access is a new key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewDeployKey {
    pub title: String,
    pub key: String,
    pub read_only: bool,
}

impl NewDeployKey {
    /// The JSON the forge receives.
    pub fn body(&self) -> Value {
        json!({"title": self.title, "key": self.key, "read_only": self.read_only})
    }
}

/// A branch protection to create: the rule's name, whether pushing and applying it to admins hold, and the optional
/// fields, each sent only when it is `Some`. The field list is the one a declaration may state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NewBranchProtection {
    pub rule_name: String,
    pub enable_push: bool,
    pub apply_to_admins: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_push_whitelist: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_whitelist_deploy_keys: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_whitelist_usernames: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_whitelist_teams: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_merge_whitelist: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_whitelist_usernames: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_whitelist_teams: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_status_check: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_check_contexts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_file_patterns: Option<String>,
}

impl NewBranchProtection {
    /// The JSON the forge receives.
    pub fn body(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// A branch protection edit: exactly the fields it is given (a field left `None` is not sent). There is no rule name:
/// it names the rule in the path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BranchProtectionEdit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_push: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_to_admins: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_push_whitelist: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_whitelist_deploy_keys: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_whitelist_usernames: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_whitelist_teams: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_merge_whitelist: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_whitelist_usernames: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_whitelist_teams: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_status_check: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_check_contexts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_file_patterns: Option<String>,
}

impl BranchProtectionEdit {
    /// Set the field `key` (a boolean, a list of strings, or `protected_file_patterns` a string, by the field's
    /// type). Any other name — `rule_name` included — or a value of the wrong type is [`Error::Invalid`].
    pub fn set(&mut self, key: &str, value: &Value) -> Result<()> {
        let flag = |slot: &mut Option<bool>| -> Result<()> {
            *slot =
                Some(value.as_bool().ok_or_else(|| {
                    Error::Invalid(format!("the field {key} takes true or false"))
                })?);
            Ok(())
        };
        let list = |slot: &mut Option<Vec<String>>| -> Result<()> {
            let items = value.as_array().ok_or_else(|| {
                Error::Invalid(format!("the field {key} takes a list of strings"))
            })?;
            let mut texts = Vec::with_capacity(items.len());
            for item in items {
                texts.push(item.as_str().map(str::to_owned).ok_or_else(|| {
                    Error::Invalid(format!("the field {key} takes a list of strings"))
                })?);
            }
            *slot = Some(texts);
            Ok(())
        };
        match key {
            "enable_push" => flag(&mut self.enable_push)?,
            "apply_to_admins" => flag(&mut self.apply_to_admins)?,
            "enable_push_whitelist" => flag(&mut self.enable_push_whitelist)?,
            "push_whitelist_deploy_keys" => flag(&mut self.push_whitelist_deploy_keys)?,
            "push_whitelist_usernames" => list(&mut self.push_whitelist_usernames)?,
            "push_whitelist_teams" => list(&mut self.push_whitelist_teams)?,
            "enable_merge_whitelist" => flag(&mut self.enable_merge_whitelist)?,
            "merge_whitelist_usernames" => list(&mut self.merge_whitelist_usernames)?,
            "merge_whitelist_teams" => list(&mut self.merge_whitelist_teams)?,
            "enable_status_check" => flag(&mut self.enable_status_check)?,
            "status_check_contexts" => list(&mut self.status_check_contexts)?,
            "protected_file_patterns" => {
                self.protected_file_patterns = Some(
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| Error::Invalid(format!("the field {key} takes a string")))?,
                )
            }
            _ => {
                return Err(Error::Invalid(format!(
                    "{key} is not a branch protection field"
                )))
            }
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The JSON the forge receives: exactly the fields that were set.
    pub fn body(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

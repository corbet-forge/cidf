//! Teams of an organization and the organization Actions secrets: the types of the administering reads and writes
//! ([`Manage`](crate::Manage) reads them, [`Edit`](crate::Edit) writes them). A team is limited to the repositories
//! it names (never all of them by default) and carries one permission over its units; an organization secret is a
//! name only when read (the forge never returns a value) and a value only when written.
use crate::{Error, Result};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// A team of an organization, as the forge describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Team {
    /// The forge's numeric id: stays when the team is renamed, and addresses every later change of the team.
    pub id: u64,
    pub name: String,
    pub description: String,
    /// The team's permission (`read`, `write`, … as the forge writes it).
    pub permission: String,
    /// Whether the team covers every repository of the organization.
    pub includes_all_repositories: bool,
    /// The permission over each unit (`repo.code`, …); empty when the forge states none.
    pub units_map: BTreeMap<String, String>,
}

impl Team {
    pub(crate) fn read(v: &Value) -> Result<Self> {
        let text = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default();
        let id = v
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| Error::Answer("a team without an id".into()))?;
        let name = v
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| Error::Answer("a team without a name".into()))?;
        let mut units_map = BTreeMap::new();
        if let Some(map) = v.get("units_map").and_then(Value::as_object) {
            for (unit, permission) in map {
                if let Some(permission) = permission.as_str() {
                    units_map.insert(unit.clone(), permission.to_owned());
                }
            }
        }
        Ok(Self {
            id,
            name: name.to_owned(),
            description: text("description").to_owned(),
            permission: text("permission").to_owned(),
            includes_all_repositories: v
                .get("includes_all_repositories")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            units_map,
        })
    }
}

/// What creating or editing a team sends: the body is the same for both. Carries no field for what is public or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamEdit {
    pub name: String,
    pub description: String,
    pub permission: String,
    pub includes_all_repositories: bool,
    pub can_create_org_repo: bool,
    /// The units the permission covers, in the order given.
    pub units: Vec<String>,
    /// The team's permission over each of `units`.
    pub units_map: BTreeMap<String, String>,
}

impl TeamEdit {
    /// A team limited to named repositories, which may not create organization repositories, with `permission` over
    /// `units`.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        permission: impl Into<String>,
        units: Vec<String>,
    ) -> Self {
        let permission = permission.into();
        let units_map = units
            .iter()
            .map(|unit| (unit.clone(), permission.clone()))
            .collect();
        Self {
            name: name.into(),
            description: description.into(),
            permission,
            includes_all_repositories: false,
            can_create_org_repo: false,
            units,
            units_map,
        }
    }

    /// The JSON the forge receives.
    pub fn body(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

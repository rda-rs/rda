//! Reading the changes of an audit log entry as types.

use serde_core::de::DeserializeOwned;

use super::{AuditLogEntry, AuditLogObjectChange};
use crate::gateway::GuildAuditLogEntryCreate;
use crate::id::RoleId;
use crate::raw::RawValue;
use crate::str::Str;

// discord: developers/resources/audit-log.mdx, "Audit Log Change
// Exceptions": role changes of a member use the keys `$add` and `$remove`,
// and their `new_value` is an array of objects with the role `id` and
// `name`.
const ADDED: &str = "$add";
const REMOVED: &str = "$remove";

/// A role that a member was given or lost, as an audit log entry names it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChangedRole {
    /// The role's ID.
    pub id: RoleId,
    /// The role's name at the time.
    pub name: Str,
}

impl AuditLogObjectChange {
    /// The value before the change as a `T`: `String` for a name,
    /// `Permissions` for permissions, `Timestamp` for the end of a timeout
    /// and so on, as in the changed object. `None` when there was no value
    /// or it is not a `T`; [`old_value`](Self::old_value) has the raw one.
    pub fn old_as<T: DeserializeOwned>(&self) -> Option<T> {
        self.old_value.as_ref()?.to_typed().ok()
    }

    /// The value after the change as a `T`, like
    /// [`old_as`](Self::old_as). `None` also when the field was cleared.
    pub fn new_as<T: DeserializeOwned>(&self) -> Option<T> {
        self.new_value.as_ref()?.to_typed().ok()
    }
}

fn change<'a>(
    changes: Option<&'a [AuditLogObjectChange]>,
    key: &str,
) -> Option<&'a AuditLogObjectChange> {
    changes?
        .iter()
        .find(|change| change.key.as_deref() == Some(key))
}

fn roles(changes: Option<&[AuditLogObjectChange]>, key: &str) -> Vec<ChangedRole> {
    let Some(RawValue::Array(roles)) =
        change(changes, key).and_then(|change| change.new_value.as_ref())
    else {
        return Vec::new();
    };
    let role = |role: &RawValue| {
        Some(ChangedRole {
            id: role.get("id")?.to_typed().ok()?,
            name: role.get("name")?.as_str()?.into(),
        })
    };
    roles.iter().filter_map(role).collect()
}

macro_rules! readers {
    ($($module:ident::$entry:ident),*) => {$(
        impl $entry {
            /// The change of the field `key`, by the name Discord gives it
            /// (`"name"`, `"nick"`, `"communication_disabled_until"`);
            /// `None` when the action did not change it. Read its values
            /// with [`old_as`](AuditLogObjectChange::old_as) and
            /// [`new_as`](AuditLogObjectChange::new_as).
            ///
            /// # Examples
            ///
            /// ```
            #[doc = concat!("use rda_model::", stringify!($module), "::", stringify!($entry), ";")]
            ///
            #[doc = concat!("fn describe(entry: &", stringify!($entry), ") -> Option<String> {")]
            ///     let name = entry.change("name")?;
            ///     let (old, new) = (name.old_as::<String>()?, name.new_as::<String>()?);
            ///     Some(format!("{old} is now called {new}"))
            /// }
            /// ```
            pub fn change(&self, key: &str) -> Option<&AuditLogObjectChange> {
                change(self.changes.as_deref(), key)
            }

            /// The roles the member was given, for an entry of the type
            /// `MEMBER_ROLE_UPDATE`; empty for other entries.
            pub fn roles_added(&self) -> Vec<ChangedRole> {
                roles(self.changes.as_deref(), ADDED)
            }

            /// The roles the member lost, for an entry of the type
            /// `MEMBER_ROLE_UPDATE`; empty for other entries.
            pub fn roles_removed(&self) -> Vec<ChangedRole> {
                roles(self.changes.as_deref(), REMOVED)
            }
        }
    )*};
}

readers!(audit_log::AuditLogEntry, gateway::GuildAuditLogEntryCreate);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::Permissions;

    #[test]
    fn changes_are_read_as_the_type_of_their_field() {
        let mut json = br#"{"id": "1", "action_type": 25, "target_id": "5", "user_id": "6",
            "guild_id": "9", "changes": [
                {"key": "name", "old_value": "general", "new_value": "chat"},
                {"key": "permissions", "new_value": "1024"},
                {"key": "$add", "new_value": [
                    {"id": "70", "name": "Crab"}, {"id": "bad"}, {"id": "71", "name": "Cook"}]},
                {"key": "$remove", "new_value": [{"id": "72", "name": "New"}]}
            ]}"#
        .to_vec();
        let entry: GuildAuditLogEntryCreate = crate::json::from_slice(&mut json).unwrap();
        let name = entry.change("name").unwrap();
        assert_eq!(name.old_as::<String>().as_deref(), Some("general"));
        assert_eq!(name.new_as::<String>().as_deref(), Some("chat"));
        assert_eq!(name.new_as::<bool>(), None, "not that type");
        let permissions = entry.change("permissions").unwrap();
        assert_eq!(permissions.old_as::<Permissions>(), None);
        assert_eq!(
            permissions.new_as::<Permissions>(),
            Some(Permissions::VIEW_CHANNEL)
        );
        assert!(entry.change("topic").is_none());
        let names = |roles: Vec<ChangedRole>| -> Vec<(u64, String)> {
            let pair = |role: ChangedRole| (role.id.get(), role.name.to_string());
            roles.into_iter().map(pair).collect()
        };
        assert_eq!(
            names(entry.roles_added()),
            [(70, "Crab".to_owned()), (71, "Cook".to_owned())]
        );
        assert_eq!(names(entry.roles_removed()), [(72, "New".to_owned())]);
    }
}

//! Reading the changes of an audit log entry as types.

use std::collections::BTreeMap;

use serde_core::de::DeserializeOwned;

use super::{AuditLogEntry, AuditLogObjectChange};
use crate::automod::AutomodTriggerType;
use crate::channel::PermissionOverwriteType;
use crate::gateway::GuildAuditLogEntryCreate;
use crate::guild::IntegrationType;
use crate::id::{ApplicationId, ChannelId, GenericId, MessageId, RoleId};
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

    /// The value before the change as text, for a line in a log: a text as it
    /// is, a number or `true` and `false` written out. `None` when there was
    /// no value, and for a list or an object, whose
    /// [`old_value`](Self::old_value) says more.
    pub fn old_text(&self) -> Option<Str> {
        text(self.old_value.as_ref()?)
    }

    /// The value after the change as text, like [`old_text`](Self::old_text).
    pub fn new_text(&self) -> Option<Str> {
        text(self.new_value.as_ref()?)
    }
}

/// A value that is one piece of text, a number or a `bool`, as text.
fn text(value: &RawValue) -> Option<Str> {
    if let Some(text) = value.as_str() {
        return Some(text.into());
    }
    if let Ok(flag) = value.to_typed::<bool>() {
        return Some(if flag { "true" } else { "false" }.into());
    }
    if let Some(number) = value.as_i64() {
        return Some(number.to_string().into());
    }
    value
        .to_typed::<f64>()
        .ok()
        .map(|number| number.to_string().into())
}

/// The option `key` as a `T`; `None` when the entry has none.
fn option<T: std::str::FromStr>(options: Option<&BTreeMap<Str, Str>>, key: &str) -> Option<T> {
    options?.get(key)?.parse().ok()
}

/// The name of what the entry is about, from its changes.
fn target_name(
    changes: Option<&[AuditLogObjectChange]>,
    options: Option<&BTreeMap<Str, Str>>,
) -> Option<Str> {
    let named = |key| {
        let change = change(changes, key)?;
        change.new_text().or_else(|| change.old_text())
    };
    named("name")
        .or_else(|| named("code"))
        .or_else(|| options?.get("role_name").cloned())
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

            /// The channel it happened in or, for a moved member, where they
            /// were moved to: for messages that were deleted one by one,
            /// pinned and unpinned, voice moves, stages, voice channel
            /// statuses and what Discord's AutoMod did. `None` for other
            /// entries. A bulk delete names its channel as the entry's
            /// target instead.
            // discord: developers/resources/audit-log.mdx, "Optional Audit
            // Entry Info" (this and the options below).
            pub fn channel_id(&self) -> Option<ChannelId> {
                option(self.options.as_ref(), "channel_id")
            }

            /// The message that was pinned or unpinned; `None` for other
            /// entries.
            pub fn message_id(&self) -> Option<MessageId> {
                option(self.options.as_ref(), "message_id")
            }

            /// How many messages were deleted, members moved or
            /// disconnected, or, when channels or roles were sorted,
            /// positions changed. Discord counts up the last entry instead
            /// of writing a new one when a moderator does the same again
            /// soon, so compare it with the count seen before. `None` for
            /// other entries.
            pub fn count(&self) -> Option<u64> {
                option(self.options.as_ref(), "count")
            }

            /// How many members a prune removed; `None` for other entries.
            pub fn members_removed(&self) -> Option<u64> {
                option(self.options.as_ref(), "members_removed")
            }

            /// The name of the AutoMod rule that acted; `None` for other
            /// entries.
            pub fn rule_name(&self) -> Option<&str> {
                let options = self.options.as_ref()?;
                Some(options.get("auto_moderation_rule_name")?)
            }

            /// What the AutoMod rule that acted looks for, such as keywords
            /// or spam; `None` for other entries.
            pub fn rule_trigger_type(&self) -> Option<AutomodTriggerType> {
                option(self.options.as_ref(), "auto_moderation_rule_trigger_type")
                    .map(AutomodTriggerType::from_value)
            }

            /// The application whose command permissions were changed; `None`
            /// for other entries.
            pub fn application_id(&self) -> Option<ApplicationId> {
                option(self.options.as_ref(), "application_id")
            }

            /// For how many days members had to be inactive for a prune to
            /// remove them; `None` for other entries.
            pub fn prune_days(&self) -> Option<u64> {
                option(self.options.as_ref(), "delete_member_days")
            }

            /// Whose permission overwrite in a channel was made, changed or
            /// deleted: a role or a member, as
            /// [`overwrite_kind`](Self::overwrite_kind) tells. `None` for
            /// other entries. The channel is the
            /// [`target_id`](Self::target_id).
            pub fn overwrite_id(&self) -> Option<GenericId> {
                option(self.options.as_ref(), "id")
            }

            /// Whether the permission overwrite is one of a role or of a
            /// member; `None` for entries that are not about an overwrite.
            pub fn overwrite_kind(&self) -> Option<PermissionOverwriteType> {
                option(self.options.as_ref(), "type").map(PermissionOverwriteType::from_value)
            }

            /// The kind of integration, such as Twitch, that kicked a member
            /// or changed their roles; `None` when a person or a bot did it,
            /// and for other entries.
            pub fn integration_type(&self) -> Option<IntegrationType> {
                let options = self.options.as_ref()?;
                let kind = options.get("integration_type")?;
                Some(IntegrationType::from_value(kind))
            }

            /// The new status text of a voice channel; `None` for other
            /// entries.
            pub fn voice_status(&self) -> Option<&str> {
                let options = self.options.as_ref()?;
                Some(options.get("status")?)
            }

            /// The name of what was created, changed or deleted, as far as
            /// the entry tells: its new name, else the old one, an invite's
            /// code, or the role of a permission overwrite. An entry names
            /// only what changed, so a channel that got a new topic has no
            /// name here; look it up by [`target_id`](Self::target_id).
            pub fn target_name(&self) -> Option<Str> {
                target_name(self.changes.as_deref(), self.options.as_ref())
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

    #[test]
    fn options_and_names_are_read() {
        let entry = |json: &str| -> AuditLogEntry { serde_json::from_str(json).unwrap() };
        let deleted = entry(
            r#"{"id": "1", "action_type": 72, "target_id": "5", "user_id": "6",
            "options": {"channel_id": "7", "count": "3"}}"#,
        );
        assert_eq!(deleted.channel_id().map(|id| id.get()), Some(7));
        assert_eq!(deleted.count(), Some(3));
        assert_eq!(
            (deleted.message_id(), deleted.members_removed()),
            (None, None)
        );
        assert_eq!((deleted.rule_name(), deleted.target_name()), (None, None));

        let changed = entry(
            r#"{"id": "1", "action_type": 11, "target_id": "5", "user_id": "6", "changes": [
            {"key": "name", "old_value": "general"},
            {"key": "nsfw", "old_value": false, "new_value": true},
            {"key": "bitrate", "new_value": 64000},
            {"key": "tags", "new_value": []}]}"#,
        );
        assert_eq!(changed.target_name().as_deref(), Some("general"));
        let texts = |key: &str| {
            let change = changed.change(key).unwrap();
            [change.old_text(), change.new_text()].map(|text| text.map(String::from))
        };
        assert_eq!(texts("nsfw"), [Some("false".into()), Some("true".into())]);
        assert_eq!(texts("bitrate"), [None, Some("64000".into())]);
        assert_eq!(texts("tags"), [None, None]);

        let overwrite = entry(
            r#"{"id": "1", "action_type": 13, "target_id": "5", "user_id": "6",
            "options": {"id": "8", "type": "0", "role_name": "Mod"}}"#,
        );
        assert_eq!(overwrite.target_name().as_deref(), Some("Mod"));
        assert_eq!(overwrite.overwrite_id().map(|id| id.get()), Some(8));
        assert_eq!(
            overwrite.overwrite_kind(),
            Some(PermissionOverwriteType::Role)
        );
    }

    #[test]
    fn every_documented_option_has_a_reader() {
        let entry = |options: &str| -> AuditLogEntry {
            let json = format!(
                r#"{{"id": "1", "action_type": 1, "target_id": "5", "user_id": "6",
                "options": {options}}}"#
            );
            serde_json::from_str(&json).unwrap()
        };
        let blocked = entry(
            r#"{"auto_moderation_rule_trigger_type": "5", "auto_moderation_rule_name": "Pings"}"#,
        );
        assert_eq!(
            blocked.rule_trigger_type(),
            Some(AutomodTriggerType::MentionSpam)
        );
        let command = entry(r#"{"application_id": "7"}"#);
        assert_eq!(command.application_id().map(|id| id.get()), Some(7));
        assert_eq!(
            entry(r#"{"delete_member_days": "30"}"#).prune_days(),
            Some(30)
        );
        assert_eq!(
            entry(r#"{"integration_type": "twitch"}"#).integration_type(),
            Some(IntegrationType::Twitch)
        );
        assert_eq!(
            entry(r#"{"status": "Movie night"}"#).voice_status(),
            Some("Movie night")
        );

        // A value RDA does not know is kept; one that is no number is left out.
        let odd = entry(r#"{"type": "9", "id": "x", "delete_member_days": "many"}"#);
        assert_eq!(odd.overwrite_kind().map(|kind| kind.value()), Some(9));
        assert_eq!((odd.overwrite_id(), odd.prune_days()), (None, None));
        assert!(odd.rule_trigger_type().is_none() && odd.integration_type().is_none());
        assert!(odd.application_id().is_none() && odd.voice_status().is_none());
    }
}

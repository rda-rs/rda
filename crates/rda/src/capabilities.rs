//! What the bot's application is set up for, read once at startup.
//!
//! Several Discord settings live in the Developer Portal, not in code, and
//! a mismatch shows up only as a confusing failure later: a privileged
//! intent that is not enabled closes the gateway with 4014, and an
//! interactions endpoint URL makes Discord send interactions there instead
//! of over the gateway, so commands seem to do nothing. [`capabilities`]
//! reads the application (`GET /applications/@me`) and
//! [`Capabilities::warnings`] explains such mismatches before they bite.

use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_model::application::{
    ApplicationEventWebhooksStatus, ApplicationIntegrationType, PrivateApplication,
};
use rda_model::flags::ApplicationFlags;
use rda_model::gateway::Intents;
use rda_model::id::{ApplicationId, UserId};

/// From this many servers on, a bot is warned that its privileged intents
/// will need an approval. Discord counts the users who can see the bot,
/// which it does not tell; the servers are only a hint.
// discord: developers/events/gateway.mdx, "Privileged Intent Access
// Review": review is needed above 10,000 unique users.
const LARGE_BOT_GUILDS: u64 = 100;

/// Whether a privileged intent may be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Approval {
    /// Not enabled; requesting it closes the gateway (4014).
    Off,
    /// Switched on in the Developer Portal, without a review. That is
    /// enough while fewer than 10,000 users can see the bot.
    Limited,
    /// Approved by Discord after a review.
    Approved,
}

impl Approval {
    fn from_flags(
        flags: ApplicationFlags,
        approved: ApplicationFlags,
        limited: ApplicationFlags,
    ) -> Self {
        if flags.contains(approved) {
            Self::Approved
        } else if flags.contains(limited) {
            Self::Limited
        } else {
            Self::Off
        }
    }

    /// Whether the intent may be requested.
    pub fn allowed(self) -> bool {
        self != Self::Off
    }
}

/// What the application is set up for.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Capabilities {
    /// The application ID.
    pub application_id: ApplicationId,
    /// The application's name.
    pub name: String,
    /// The `GUILD_PRESENCES` intent.
    pub presence: Approval,
    /// The `GUILD_MEMBERS` intent.
    pub guild_members: Approval,
    /// The `MESSAGE_CONTENT` intent.
    pub message_content: Approval,
    /// Whether an interactions endpoint URL is set: Discord then sends
    /// interactions to that URL, not over the gateway.
    pub interactions_endpoint: bool,
    /// Whether webhook events are enabled.
    pub webhook_events: bool,
    /// Whether users can install the app to their account.
    pub user_install: bool,
    /// Whether the app has an Activity.
    pub embedded: bool,
    /// Whether verification is held because of unusual growth.
    pub verification_pending: bool,
    /// About how many servers the app is in; 0 when Discord leaves the
    /// count out.
    pub guild_count: u64,
    /// All application flags, `flags_new` included.
    pub flags: ApplicationFlags,
    /// The users who own the application: for an application owned by a
    /// team, the team's owner and its accepted members with the admin or
    /// developer role (not read-only members); otherwise the application's
    /// owner. `owners_only` commands use this list.
    pub owners: Vec<UserId>,
}

// discord: developers/topics/teams.mdx: an application owned by a team has
// a placeholder user as its `owner`; the people are the team's members, and
// only those with membership state ACCEPTED (2) belong to the team. "Team
// Member Role Types": the owner (`owner_user_id`), admins and developers
// can manage the app and reset its bot token; read-only members can only
// view information about it.
/// The owners of `application`: the team's owner and its accepted admins
/// and developers, or the application's owner without a team. Read-only
/// members, and roles this version does not know, are left out.
fn owners_of(application: &PrivateApplication) -> Vec<UserId> {
    use rda_model::application::{TeamMemberRole, TeamMembershipState};
    let Some(team) = &application.team else {
        return application.owner.iter().map(|owner| owner.id).collect();
    };
    let mut owners = vec![team.owner_user_id];
    owners.extend(
        team.members
            .iter()
            .filter(|member| {
                member.membership_state == TeamMembershipState::Accepted
                    && matches!(
                        member.role,
                        TeamMemberRole::Admin | TeamMemberRole::Developer
                    )
            })
            .map(|member| member.user.id)
            .filter(|id| *id != team.owner_user_id),
    );
    owners
}

impl Capabilities {
    /// Reads the capabilities from an application object.
    pub fn from_application(application: &PrivateApplication) -> Self {
        use ApplicationFlags as Flag;
        let flags = application.all_flags();
        Self {
            application_id: application.id,
            name: application.name.to_string(),
            presence: Approval::from_flags(
                flags,
                Flag::GATEWAY_PRESENCE,
                Flag::GATEWAY_PRESENCE_LIMITED,
            ),
            guild_members: Approval::from_flags(
                flags,
                Flag::GATEWAY_GUILD_MEMBERS,
                Flag::GATEWAY_GUILD_MEMBERS_LIMITED,
            ),
            message_content: Approval::from_flags(
                flags,
                Flag::GATEWAY_MESSAGE_CONTENT,
                Flag::GATEWAY_MESSAGE_CONTENT_LIMITED,
            ),
            interactions_endpoint: application
                .interactions_endpoint_url
                .as_ref()
                .is_some_and(|url| !url.is_empty()),
            webhook_events: application.event_webhooks_status
                == Some(ApplicationEventWebhooksStatus::Enabled),
            user_install: application
                .integration_types_config
                .as_ref()
                .is_some_and(|config| {
                    config.contains_key(&ApplicationIntegrationType::UserInstall)
                }),
            embedded: flags.contains(Flag::EMBEDDED),
            verification_pending: flags.contains(Flag::VERIFICATION_PENDING_GUILD_LIMIT),
            guild_count: application
                .approximate_guild_count
                .and_then(|count| u64::try_from(count).ok())
                .unwrap_or(0),
            flags,
            owners: owners_of(application),
        }
    }

    fn privileged(&self) -> [(Intents, Approval, &'static str); 3] {
        [
            (Intents::GUILD_PRESENCES, self.presence, "GUILD_PRESENCES"),
            (Intents::GUILD_MEMBERS, self.guild_members, "GUILD_MEMBERS"),
            (
                Intents::MESSAGE_CONTENT,
                self.message_content,
                "MESSAGE_CONTENT",
            ),
        ]
    }

    /// The privileged intents in `requested` that are not enabled; empty when
    /// the bot may use all of them.
    pub fn missing_intents(&self, requested: Intents) -> Intents {
        self.privileged()
            .into_iter()
            .filter(|(intent, approval, _)| requested.contains(*intent) && !approval.allowed())
            .fold(Intents::empty(), |missing, (intent, ..)| missing | intent)
    }

    /// Problems for a gateway bot requesting `intents`, as sentences that
    /// say what to do. Empty when everything fits.
    pub fn warnings(&self, intents: Intents) -> Vec<String> {
        let mut warnings = Vec::new();
        let missing = self.missing_intents(intents);
        if !missing.is_empty() {
            warnings.push(format!(
                "the privileged intents {} are not enabled, so the gateway would close with \
                 4014; enable them in the Developer Portal under Bot > Privileged Gateway \
                 Intents, or stop requesting them",
                missing
                    .iter_names()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if self.interactions_endpoint {
            warnings.push(
                "an Interactions Endpoint URL is set, so interactions are sent there and not \
                 over the gateway; clear it under General Information in the Developer Portal \
                 to receive them here"
                    .to_owned(),
            );
        }
        let limited = self
            .privileged()
            .into_iter()
            .any(|(intent, approval, _)| intents.contains(intent) && approval == Approval::Limited);
        if limited && self.guild_count >= LARGE_BOT_GUILDS {
            warnings.push(
                "some privileged intents are switched on without Discord's approval, which is \
                 enough only while fewer than 10,000 users can see the bot; apply for them in \
                 the Developer Portal before it grows past that"
                    .to_owned(),
            );
        }
        warnings
    }
}

/// Reads the bot's application and its [`Capabilities`].
///
/// # Errors
///
/// [`HttpError`] when the request fails (an invalid token among others).
pub async fn capabilities(http: &Http) -> Result<Capabilities, HttpError> {
    let application = http.api().get_my_application().await?;
    Ok(Capabilities::from_application(&application))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn application(flags: ApplicationFlags, endpoint: &str) -> PrivateApplication {
        let json = format!(
            r#"{{"id": "3", "name": "Bot", "description": "", "flags": {low}, "flags_new": "{flags}",
            "interactions_endpoint_url": "{endpoint}", "verify_key": "k", "redirect_uris": [],
            "owner": {{"id": "1", "username": "o", "discriminator": "0"}},
            "approximate_guild_count": 120, "approximate_user_install_count": 0,
            "approximate_user_authorization_count": 0, "explicit_content_filter": 0, "eligible_oauth2_scopes": [],
            "integration_types_config": {{"0": {{}}, "1": {{}}}}, "event_webhooks_status": 2}}"#,
            flags = flags.bits(),
            low = flags.bits() & 0x7FFF_FFFF,
        );
        <PrivateApplication as rda_model::json::FromJson>::from_json(&mut json.into_bytes())
            .expect("a valid application")
    }

    #[test]
    fn flags_become_approvals_and_warnings() {
        let capabilities = Capabilities::from_application(&application(
            ApplicationFlags::GATEWAY_MESSAGE_CONTENT_LIMITED
                | ApplicationFlags::GATEWAY_GUILD_MEMBERS,
            "",
        ));
        assert_eq!(capabilities.message_content, Approval::Limited);
        assert_eq!(capabilities.guild_members, Approval::Approved);
        assert_eq!(capabilities.presence, Approval::Off);
        assert!(capabilities.user_install && capabilities.webhook_events);
        assert!(!capabilities.interactions_endpoint);
        assert_eq!(
            capabilities.missing_intents(Intents::GUILD_PRESENCES | Intents::GUILD_MEMBERS),
            Intents::GUILD_PRESENCES
        );
        assert!(capabilities.warnings(Intents::GUILD_MEMBERS).is_empty());
        let warnings = capabilities.warnings(Intents::GUILD_PRESENCES | Intents::MESSAGE_CONTENT);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("4014") && warnings[1].contains("10,000 users"));

        let endpoint = Capabilities::from_application(&application(
            ApplicationFlags::empty(),
            "https://example.com/i",
        ));
        assert!(endpoint.warnings(Intents::empty())[0].contains("Interactions Endpoint URL"));
    }

    #[test]
    fn owners_are_the_team_owner_admins_and_developers_or_the_owner() {
        assert_eq!(
            Capabilities::from_application(&application(ApplicationFlags::empty(), "")).owners,
            [UserId::new(1).unwrap()]
        );
        let member = |id: u64, state: u8, role: &str| {
            format!(
                r#"{{"membership_state": {state}, "permissions": ["*"], "role": "{role}",
                "team_id": "9", "user": {{"id": "{id}", "username": "m", "discriminator": "0"}}}}"#
            )
        };
        let team = format!(
            r#""team": {{"id": "9", "icon": null, "name": "Team", "owner_user_id": "10",
            "members": [{}, {}, {}, {}, {}]}}, "owner""#,
            member(10, 2, "admin"),
            member(11, 1, "developer"),
            member(12, 2, "developer"),
            member(13, 2, "read_only"),
            member(14, 2, "admin"),
        );
        let json = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0, "flags_new": "0",
            "verify_key": "k", "redirect_uris": [],
            "owner": {"id": "1", "username": "team12345", "discriminator": "0"},
            "approximate_guild_count": 0, "approximate_user_install_count": 0,
            "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
            "eligible_oauth2_scopes": []}"#
            .replace(r#""owner""#, &team);
        let application =
            <PrivateApplication as rda_model::json::FromJson>::from_json(&mut json.into_bytes())
                .expect("a valid application");
        // The invited member (11) is not an owner yet, and a read-only
        // member (13) never is.
        assert_eq!(
            Capabilities::from_application(&application).owners,
            [10, 12, 14].map(|id| UserId::new(id).unwrap())
        );
    }

    #[test]
    fn missing_flags_add_no_bits() {
        // discord: developers/resources/application.mdx, "Application
        // Structure": `flags?` and `flags_new?`.
        let json = r#"{"id": "3", "name": "Bot", "description": "", "verify_key": "k",
            "redirect_uris": [], "owner": {"id": "1", "username": "o", "discriminator": "0"},
            "approximate_guild_count": 0, "approximate_user_install_count": 0,
            "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
            "eligible_oauth2_scopes": [], "team": null}"#;
        let application = <PrivateApplication as rda_model::json::FromJson>::from_json(
            &mut json.as_bytes().to_vec(),
        )
        .expect("an application without flags");
        let capabilities = Capabilities::from_application(&application);
        assert!(capabilities.flags.is_empty());
        assert_eq!(capabilities.message_content, Approval::Off);
    }
}

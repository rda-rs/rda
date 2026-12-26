use super::*;

const PREFIX: &str = "https://discord.com/oauth2/authorize?client_id=157730590492196864";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

fn app() -> ApplicationId {
    ApplicationId::new(157730590492196864).unwrap()
}

fn guild() -> GuildId {
    GuildId::new(290926792226357250).unwrap()
}

fn query(url: &AuthorizationUrl) -> String {
    let built = url.build().unwrap();
    built.strip_prefix(PREFIX).unwrap().to_owned()
}

#[test]
fn bare_link_uses_default_install_settings() {
    assert_eq!(query(&AuthorizationUrl::new(app())), "");
    let url = AuthorizationUrl::new(app())
        .permissions(Permissions::ADMINISTRATOR)
        .guild(guild())
        .disable_guild_select();
    assert_eq!(
        query(&url),
        "&permissions=8&guild_id=290926792226357250&disable_guild_select=true"
    );
}

#[test]
fn guild_select_with_a_condition_matches_the_plain_setter() {
    let url = || AuthorizationUrl::new(app()).guild(guild());
    assert_eq!(
        url().disable_guild_select_if(true),
        url().disable_guild_select()
    );
    let unlocked = url().disable_guild_select().disable_guild_select_if(false);
    assert_eq!(query(&unlocked), "&guild_id=290926792226357250");
}

#[test]
fn bot_invite_matches_the_docs_example() {
    // discord: developers/topics/oauth2.mdx, "Bot Authorization Flow" URL example
    let url = AuthorizationUrl::bot(app()).permissions(Permissions::CREATE_INSTANT_INVITE);
    assert_eq!(
        url.build().unwrap(),
        "https://discord.com/oauth2/authorize?client_id=157730590492196864&scope=bot&permissions=1"
    );
}

#[test]
fn empty_permissions_are_written() {
    let url = AuthorizationUrl::bot(app()).permissions(Permissions::empty());
    assert_eq!(query(&url), "&scope=bot&permissions=0");
}

#[test]
fn code_grant_matches_the_docs_example() {
    // discord: developers/topics/oauth2.mdx, "Authorization URL Example"
    let url = AuthorizationUrl::code(app())
        .scopes([OAuth2Scope::Identify, OAuth2Scope::GuildsJoin])
        .state("15773059ghq9183habn")
        .redirect_uri("https://nicememe.website")
        .prompt(Prompt::Consent)
        .integration_type(ApplicationIntegrationType::GuildInstall);
    assert_eq!(
        query(&url),
        "&response_type=code&scope=identify%20guilds.join&integration_type=0\
         &redirect_uri=https%3A%2F%2Fnicememe.website&state=15773059ghq9183habn&prompt=consent"
    );
}

#[test]
fn every_parameter_together() {
    let url = AuthorizationUrl::code(app())
        .scopes([OAuth2Scope::Bot, OAuth2Scope::Identify])
        .permissions(Permissions::SEND_MESSAGES)
        .guild(guild())
        .disable_guild_select()
        .integration_type(ApplicationIntegrationType::GuildInstall)
        .redirect_uri("https://example.com/a b?c=d&e")
        .state("x/y+z")
        .prompt(Prompt::None)
        .code_challenge(CHALLENGE);
    assert_eq!(
        query(&url),
        "&response_type=code&scope=bot%20identify&permissions=2048\
         &guild_id=290926792226357250&disable_guild_select=true&integration_type=0\
         &redirect_uri=https%3A%2F%2Fexample.com%2Fa%20b%3Fc%3Dd%26e\
         &state=x%2Fy%2Bz&prompt=none\
         &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256"
    );
}

#[test]
fn duplicate_scopes_are_skipped() {
    let url = AuthorizationUrl::bot(app()).scopes([
        OAuth2Scope::Bot,
        OAuth2Scope::ApplicationsCommands,
        OAuth2Scope::ApplicationsCommands,
    ]);
    assert_eq!(query(&url), "&scope=bot%20applications.commands");
}

#[test]
fn unknown_scopes_pass_through() {
    let url = AuthorizationUrl::code(app()).scope(OAuth2Scope::from_value("identify.premium"));
    assert_eq!(query(&url), "&response_type=code&scope=identify.premium");
}

#[test]
fn user_install_of_commands() {
    let url = AuthorizationUrl::new(app())
        .scope(OAuth2Scope::ApplicationsCommands)
        .integration_type(ApplicationIntegrationType::UserInstall);
    assert_eq!(
        query(&url),
        "&scope=applications.commands&integration_type=1"
    );
}

#[test]
fn guild_with_commands_scope_only() {
    let url = AuthorizationUrl::new(app())
        .scope(OAuth2Scope::ApplicationsCommands)
        .guild(guild());
    assert_eq!(
        query(&url),
        "&scope=applications.commands&guild_id=290926792226357250"
    );
}

#[test]
fn implicit_grant() {
    let url = AuthorizationUrl::new(app())
        .response_type(ResponseType::Token)
        .scope(OAuth2Scope::Identify);
    assert_eq!(query(&url), "&response_type=token&scope=identify");
}

#[test]
fn invalid_scopes_are_rejected() {
    for value in ["", "identify email", "a\"b", "a\\b", "\u{e9}"] {
        let error = AuthorizationUrl::code(app())
            .scope(OAuth2Scope::from_value(value))
            .build()
            .unwrap_err();
        assert_eq!(
            error,
            AuthorizationUrlError::InvalidScope {
                scope: OAuth2Scope::from_value(value)
            }
        );
    }
}

#[test]
fn grant_parameters_need_scopes() {
    let cases = [
        (AuthorizationUrl::code(app()), "response_type"),
        (
            AuthorizationUrl::new(app()).integration_type(ApplicationIntegrationType::GuildInstall),
            "integration_type",
        ),
        (
            AuthorizationUrl::new(app()).redirect_uri("https://a.b"),
            "redirect_uri",
        ),
        (AuthorizationUrl::new(app()).state("s"), "state"),
        (
            AuthorizationUrl::new(app()).prompt(Prompt::Consent),
            "prompt",
        ),
        (
            AuthorizationUrl::new(app()).code_challenge(CHALLENGE),
            "code_challenge",
        ),
    ];
    for (url, parameter) in cases {
        assert_eq!(
            url.build(),
            Err(AuthorizationUrlError::NoScopes { parameter })
        );
    }
}

#[test]
fn permissions_need_the_bot_scope() {
    let error = AuthorizationUrl::new(app())
        .scope(OAuth2Scope::ApplicationsCommands)
        .permissions(Permissions::SEND_MESSAGES)
        .build()
        .unwrap_err();
    assert_eq!(
        error,
        AuthorizationUrlError::MissingBotScope {
            parameter: "permissions"
        }
    );
    assert!(error.to_string().contains("OAuth2Scope::Bot"));
}

#[test]
fn guild_needs_an_install_scope() {
    let error = AuthorizationUrl::code(app())
        .scope(OAuth2Scope::Identify)
        .guild(guild())
        .build()
        .unwrap_err();
    assert_eq!(
        error,
        AuthorizationUrlError::MissingBotScope {
            parameter: "guild_id"
        }
    );
    assert!(error.to_string().contains("applications.commands"));
}

#[test]
fn disable_guild_select_needs_a_guild() {
    let error = AuthorizationUrl::bot(app())
        .disable_guild_select()
        .build()
        .unwrap_err();
    assert_eq!(error, AuthorizationUrlError::GuildSelectWithoutGuild);
}

#[test]
fn user_scopes_need_a_response_type() {
    let error = AuthorizationUrl::bot(app())
        .scope(OAuth2Scope::Identify)
        .build()
        .unwrap_err();
    assert_eq!(
        error,
        AuthorizationUrlError::MissingResponseType {
            scope: OAuth2Scope::Identify
        }
    );
}

#[test]
fn role_connections_are_refused_with_the_implicit_grant() {
    let error = AuthorizationUrl::new(app())
        .response_type(ResponseType::Token)
        .scope(OAuth2Scope::RoleConnectionsWrite)
        .build()
        .unwrap_err();
    assert_eq!(
        error,
        AuthorizationUrlError::ScopeNotAllowedWithImplicitGrant {
            scope: OAuth2Scope::RoleConnectionsWrite
        }
    );
}

#[test]
fn role_connections_are_refused_with_pkce() {
    let verifier = CodeVerifier::from_random_bytes([7; 32]);
    let url = AuthorizationUrl::code(app()).scope(OAuth2Scope::RoleConnectionsWrite);
    assert!(url.clone().build().is_ok());
    let error = url.pkce(&verifier).build().unwrap_err();
    assert_eq!(
        error,
        AuthorizationUrlError::ScopeNotAllowedWithPkce {
            scope: OAuth2Scope::RoleConnectionsWrite
        }
    );
    assert!(error.to_string().contains("with PKCE"), "{error}");
}

#[test]
fn code_challenge_needs_the_code_grant() {
    let error = AuthorizationUrl::new(app())
        .response_type(ResponseType::Token)
        .scope(OAuth2Scope::Identify)
        .code_challenge(CHALLENGE)
        .build()
        .unwrap_err();
    assert_eq!(error, AuthorizationUrlError::CodeChallengeWithoutCodeGrant);
}

#[test]
fn malformed_code_challenges_are_rejected() {
    let too_short = &CHALLENGE[1..];
    let padded = format!("{too_short}=");
    let plus = CHALLENGE.replace('-', "+");
    for challenge in [too_short, padded.as_str(), plus.as_str(), ""] {
        let error = AuthorizationUrl::code(app())
            .scope(OAuth2Scope::Identify)
            .code_challenge(challenge)
            .build()
            .unwrap_err();
        assert_eq!(error, AuthorizationUrlError::InvalidCodeChallenge);
    }
}

#[test]
fn values_match_discord() {
    assert_eq!(ResponseType::Code.value(), "code");
    assert_eq!(ResponseType::Token.value(), "token");
    assert_eq!(Prompt::Consent.value(), "consent");
    assert_eq!(Prompt::None.value(), "none");
}

#[test]
fn errors_explain_the_fix() {
    let errors = [
        AuthorizationUrlError::InvalidScope {
            scope: OAuth2Scope::from_value("a b"),
        },
        AuthorizationUrlError::NoScopes { parameter: "state" },
        AuthorizationUrlError::GuildSelectWithoutGuild,
        AuthorizationUrlError::MissingResponseType {
            scope: OAuth2Scope::Email,
        },
        AuthorizationUrlError::ScopeNotAllowedWithImplicitGrant {
            scope: OAuth2Scope::RoleConnectionsWrite,
        },
        AuthorizationUrlError::CodeChallengeWithoutCodeGrant,
        AuthorizationUrlError::InvalidCodeChallenge,
    ];
    for error in errors {
        let message = error.to_string();
        assert!(message.contains(';') || message.contains(':'), "{message}");
    }
}

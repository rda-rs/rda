use super::*;

#[test]
fn every_kind_has_its_released_code() {
    let kinds = [
        ErrorKind::User,
        ErrorKind::Internal,
        ErrorKind::Http,
        ErrorKind::RateLimited {
            retry_after: Duration::ZERO,
        },
        ErrorKind::MissingPermissions {
            missing: rda_model::permissions::Permissions::empty(),
            holder: PermissionHolder::Bot,
        },
        ErrorKind::MissingAccess,
        ErrorKind::PermissionsUnknown {
            reason: rda_model::permissions::UnknownReason::ChannelMissing,
        },
        ErrorKind::InteractionExpired,
        ErrorKind::HandlerTimeout {
            limit: Duration::ZERO,
        },
        ErrorKind::ModalTooLate {
            elapsed: Duration::ZERO,
        },
        ErrorKind::InvalidMessage,
        ErrorKind::CapacityExceeded,
        ErrorKind::WaitTimedOut,
        ErrorKind::Cooldown {
            remaining: Duration::ZERO,
        },
        ErrorKind::MissingSku {
            sku: rda_model::id::SkuId::new(1).unwrap(),
        },
        ErrorKind::NeedsInteraction,
        ErrorKind::Setup,
    ];
    let codes: Vec<_> = kinds.iter().map(ErrorKind::code).collect();
    assert_eq!(codes, ErrorKind::ERROR_CODES);
}

fn refused(status: u16, body: &str) -> Error {
    let error = rda_http::error::DiscordError::parse(body.as_bytes());
    HttpError::__status("POST /x", status, error, bytes_body()).into()
}

#[test]
fn problems_of_the_server_are_told_from_all_others() {
    use rda_http::error::codes;

    let problem = |status, code: u32| {
        refused(status, &format!(r#"{{"code":{code},"message":"No"}}"#)).server_problem()
    };
    for code in [codes::UNKNOWN_CHANNEL, codes::UNKNOWN_ROLE] {
        assert_eq!(problem(404, code), Some(ServerProblem::Gone));
    }
    for code in [codes::MISSING_ACCESS, codes::MISSING_PERMISSIONS, 0] {
        assert_eq!(problem(403, code), Some(ServerProblem::Forbidden));
    }
    assert_eq!(
        refused(403, "").server_problem(),
        Some(ServerProblem::Forbidden)
    );
    // Closed direct messages, a message that is gone, an outage.
    assert_eq!(problem(403, codes::CANNOT_SEND_TO_USER), None);
    assert_eq!(problem(404, codes::UNKNOWN_MESSAGE), None);
    assert_eq!(refused(500, "").server_problem(), None);

    let ban = rda_model::permissions::Permissions::BAN_MEMBERS;
    assert_eq!(
        Error::missing_bot_permissions(ban).server_problem(),
        Some(ServerProblem::Forbidden)
    );
    assert_eq!(Error::missing_user_permissions(ban).server_problem(), None);
    assert_eq!(Error::user("No").server_problem(), None);

    let told = refused(403, "").into_user("I may not write there.");
    assert_eq!(told.server_problem(), Some(ServerProblem::Forbidden));
}

#[test]
fn only_what_is_not_found_becomes_none() {
    let answer = |status| Err::<u8, _>(refused(status, "")).none_if_not_found();
    assert_eq!(Ok::<_, Error>(1).none_if_not_found().unwrap(), Some(1));
    assert_eq!(answer(404).unwrap(), None);
    assert!(answer(403).is_err());
}

#[test]
fn an_error_links_to_the_page_of_its_code_and_nothing_else() {
    let error = Error::cooldown(Duration::from_secs(3));
    assert_eq!(error.code(), "cooldown");
    assert_eq!(
        error.docs_url(),
        format!(
            "https://rda.rs/v/{}.{}/e/cooldown",
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR")
        )
    );
}

#[test]
#[cfg(feature = "gateway")]
fn a_start_up_error_reports_its_gateway_code() {
    let stopped = Error::from(crate::client::ShardStopped::new(FatalReason::TokenInvalid));
    assert_eq!(stopped.code(), "token-invalid");
    assert_eq!(stopped.docs_url(), FatalReason::TokenInvalid.docs_url());
    let intents = Error::from(crate::client::MissingIntents(vec![
        "GUILD_MEMBERS".to_owned(),
    ]));
    assert_eq!(intents.code(), "disallowed-intents");
    assert!(intents.to_string().ends_with(&format!(
        "(see {})",
        FatalReason::DisallowedIntents.docs_url()
    )));
}

#[test]
#[cfg(feature = "gateway")]
fn a_bad_token_has_one_code_wherever_it_is_found() {
    let missing =
        rda_model::secret::Token::from_env_var("RDA_TEST_TOKEN_THAT_IS_NEVER_SET").unwrap_err();
    for error in [
        Error::from(HttpError::__unauthorized("GET /gateway/bot")),
        Error::from(HttpError::__unauthorized("GET /gateway/bot"))
            .context("reading the application"),
        Error::from(missing),
    ] {
        assert_eq!(error.code(), "token-invalid", "{error}");
        assert_eq!(error.docs_url(), FatalReason::TokenInvalid.docs_url());
    }
}

#[test]
fn a_failed_command_sync_is_the_request_that_failed() {
    let outage = HttpError::__status("PUT /x", 503, None, Default::default());
    let error = Error::from(SyncError::Http(outage)).context("syncing the commands");
    assert_eq!(error.code(), "http");
    assert_eq!(error.http_error().and_then(HttpError::status), Some(503));
    // Discord may have done it; a sync can be repeated.
    assert_eq!(error.retry_class(), RetryClass::OnlyIfIdempotent);
    let limited = HttpError::__rate_limited("PUT /x", Duration::from_secs(9));
    let error = Error::from(SyncError::Http(limited));
    assert_eq!(
        error.retry_class(),
        RetryClass::After(Duration::from_secs(9))
    );
}

#[test]
#[cfg(feature = "framework")]
fn a_wrong_setup_has_its_own_code_and_is_the_configurations_fault() {
    let error = Error::from(crate::setup::BuildError::new(vec!["two of them".into()]));
    assert_eq!(error.code(), "setup");
    assert_eq!(error.culprit(), Culprit::Config);
    assert_eq!(error.retry_class(), RetryClass::Never);
}

#[test]
fn text_and_boxed_errors_convert_into_internal_errors() {
    fn text() -> Result {
        Err("the cache file is corrupt")?;
        Ok(())
    }
    fn boxed() -> Result {
        let error: Box<dyn StdError + Send + Sync> = Box::new(std::io::Error::other("gone"));
        Err(error)?;
        Ok(())
    }
    let error = text().unwrap_err();
    assert!(
        !error.is_user(),
        "only `bail!` and friends make user errors"
    );
    assert_eq!(error.to_string(), "the cache file is corrupt");
    let error = boxed().unwrap_err();
    assert_eq!(*error.kind(), ErrorKind::Internal);
    assert!(error.downcast_ref::<std::io::Error>().is_some());
}

#[test]
fn anyhow_errors_convert_with_question_mark() {
    fn load() -> anyhow::Result<u32> {
        let value: u32 = "x".parse()?;
        Ok(value)
    }
    fn handler() -> Result {
        load()
            .map(drop)
            .map_err(|error| error.context("reading the limit"))?;
        Ok(())
    }
    let error = handler().unwrap_err();
    assert!(!error.is_user());
    assert_eq!(*error.kind(), ErrorKind::Internal);
    assert_eq!(error.to_string(), "reading the limit");
    let causes: Vec<String> = error.causes().map(ToString::to_string).collect();
    assert_eq!(causes, ["invalid digit found in string"]);
}

#[test]
#[cfg(feature = "anyhow")]
fn errors_from_anyhow_downcast_to_their_original_type() {
    let error = Error::from(anyhow::Error::new(std::io::Error::other("refused")));
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .map(ToString::to_string)
            .as_deref(),
        Some("refused")
    );
}

#[test]
#[cfg(all(feature = "anyhow", not(target_arch = "wasm32")))]
fn rda_errors_keep_their_kind_through_anyhow() {
    fn check(amount: u32) -> Result {
        if amount > 10 {
            return Err(Error::user("At most 10."));
        }
        Ok(())
    }
    fn helper(amount: u32) -> anyhow::Result<()> {
        check(amount)?;
        Ok(())
    }
    fn handler() -> Result {
        helper(11)?;
        Ok(())
    }
    let through_anyhow = helper(11).unwrap_err();
    assert_eq!(through_anyhow.to_string(), "At most 10.");
    let error = handler().unwrap_err();
    assert!(error.is_user(), "still shown to the user");
    assert_eq!(error.user_message(), Some("At most 10."));
}

#[test]
fn boxed_errors_come_back_as_they_were() {
    type BoxError = Box<ErrorSource>;

    fn helper(error: Error) -> Result<(), BoxError> {
        Err(error.into_boxed())
    }
    fn handler(error: Error) -> Result {
        helper(error)?;
        Ok(())
    }
    let error = handler(Error::user("At most 10.")).unwrap_err();
    assert!(error.is_user(), "still shown to the user");
    assert_eq!(error.user_message(), Some("At most 10."));

    let refused = std::io::Error::other("refused");
    let boxed = Error::from(refused).into_user("Not saved.").into_boxed();
    let cause = boxed.source().map(ToString::to_string);
    assert_eq!(cause.as_deref(), Some("refused"));
    let error = Error::from(boxed);
    assert_eq!(error.user_message(), Some("Not saved."));
    assert!(error.downcast_ref::<std::io::Error>().is_some());
}

#[test]
fn errors_classify_by_their_source_first_then_by_kind() {
    let from_http = Error::from(HttpError::__unauthorized("GET /gateway/bot"));
    assert_eq!(from_http.retry_class(), RetryClass::Never);
    assert_eq!(from_http.culprit(), Culprit::Config);
    let rate_limited = Error::from(HttpError::__rate_limited(
        "GET /users/@me",
        Duration::from_secs(3),
    ));
    assert_eq!(
        rate_limited.retry_class(),
        RetryClass::After(Duration::from_secs(3))
    );
    let store = Error::from(rda_store::StoreError::new(
        rda_store::StoreErrorKind::Unavailable,
        "connection refused",
    ));
    assert_eq!(store.retry_class(), RetryClass::Backoff);
    assert_eq!(store.culprit(), Culprit::Infra);
    let user = Error::user("Pick a smaller number.");
    assert_eq!(user.retry_class(), RetryClass::Never);
    assert_eq!(user.culprit(), Culprit::User);
    let parse = Error::from("x".parse::<u32>().unwrap_err());
    assert_eq!(parse.culprit(), Culprit::Developer);
}

fn check(age: u32) -> Result<u32> {
    ensure!(age >= 13, "You must be at least 13, not {age}.");
    if age > 150 {
        bail!("That's not an age.");
    }
    Ok(age)
}

#[test]
fn user_errors_carry_their_message_and_internal_ones_their_cause() {
    let error = check(9).unwrap_err();
    assert!(error.is_user());
    assert_eq!(
        error.user_message(),
        Some("You must be at least 13, not 9.")
    );
    assert_eq!(check(200).unwrap_err().to_string(), "That's not an age.");

    let parsed: Result<u32> = "x".parse::<u32>().context("reading the age");
    let error = parsed.unwrap_err();
    assert_eq!(*error.kind(), ErrorKind::Internal);
    assert!(error.user_message().is_none());
    assert!(error.downcast_ref::<std::num::ParseIntError>().is_some());
    assert!(error.to_string().starts_with("reading the age: "));
    assert_eq!(error.reference().len(), 6);
    // Inside a trace, the reference is the trace's correlation ID.
    let trace = rda_base::trace::TraceContext::from_traceparent(
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
    )
    .unwrap();
    let traced = rda_base::trace::with_current(trace, || error.reference());
    assert_eq!(traced, "4bf92f");

    let missing: Option<u8> = None;
    assert_eq!(
        missing
            .or_user("Set a channel first.")
            .unwrap_err()
            .user_message(),
        Some("Set a channel first.")
    );
}

#[test]
fn discord_codes_and_not_found_are_read_from_rest_errors() {
    use rda_http::error::codes;

    let answer = |status: u16, code: u32| {
        HttpError::__status(
            "GET /x",
            status,
            rda_http::error::DiscordError::parse(
                format!(r#"{{"code": {code}, "message": "m"}}"#).as_bytes(),
            ),
            bytes_body(),
        )
    };
    let gone = Error::from(answer(404, codes::UNKNOWN_MESSAGE));
    assert_eq!(gone.discord_code(), Some(10008));
    assert!(gone.is_not_found());
    let closed = Error::from(answer(403, codes::CANNOT_SEND_TO_USER));
    assert_eq!(closed.discord_code(), Some(50007));
    assert!(closed.is_dm_closed());
    assert!(Error::from(answer(403, codes::NO_MUTUAL_GUILDS)).is_dm_closed());
    assert!(!Error::from(answer(403, codes::MISSING_ACCESS)).is_dm_closed());
    assert!(!closed.is_not_found());
    assert_eq!(Error::user("No.").discord_code(), None);
    assert!(!Error::user("No.").is_not_found());
    assert_eq!(
        Error::from(HttpError::__unauthorized("GET /gateway/bot")).discord_code(),
        None
    );
    #[cfg(feature = "framework")]
    {
        let response = crate::interaction::ResponseError::Http(answer(404, 10062));
        let error = Error::from(response);
        assert_eq!(error.discord_code(), Some(codes::UNKNOWN_INTERACTION));
        assert!(error.is_not_found());
    }
}

#[test]
fn discord_codes_become_kinds() {
    let status = |code: u32| {
        HttpError::__status(
            "POST /x",
            403,
            rda_http::error::DiscordError::parse(
                format!(r#"{{"code": {code}, "message": "m"}}"#).as_bytes(),
            ),
            bytes_body(),
        )
    };
    let lacking = rda_model::permissions::Permissions::BAN_MEMBERS;
    assert_eq!(
        *Error::missing_user_permissions(lacking).kind(),
        ErrorKind::MissingPermissions {
            missing: lacking,
            holder: PermissionHolder::User,
        }
    );
    assert!(matches!(
        *Error::from(status(50013)).kind(),
        ErrorKind::MissingPermissions {
            holder: PermissionHolder::Bot,
            ..
        }
    ));
    assert!(
        !Error::from(status(50013)).is_user(),
        "Discord's refusal stays internal"
    );
    assert_eq!(*Error::from(status(50001)).kind(), ErrorKind::MissingAccess);
    assert_eq!(
        *Error::from(status(10062)).kind(),
        ErrorKind::InteractionExpired
    );
    assert_eq!(*Error::from(status(10003)).kind(), ErrorKind::Http);

    let unreadable = Error::from(status(160014));
    assert!(unreadable.is_user());
    assert_eq!(unreadable.user_message(), Some(CANNOT_FORWARD_TEXT));
    assert_eq!(
        unreadable
            .downcast_ref::<HttpError>()
            .and_then(HttpError::code),
        Some(160014),
        "Discord's error stays the source"
    );
}

#[test]
fn unknown_permissions_ask_the_user_to_try_again() {
    use rda_model::permissions::UnknownReason;

    let error = Error::permissions_unknown(UnknownReason::RolesMissing);

    assert!(error.is_user());
    assert_eq!(error.user_message(), Some(PERMISSIONS_UNKNOWN_TEXT));
    assert_eq!(
        error.user_message_in(&crate::texts::Translator::default()),
        Some(PERMISSIONS_UNKNOWN_TEXT.to_owned())
    );
    assert_eq!(
        *error.kind(),
        ErrorKind::PermissionsUnknown {
            reason: UnknownReason::RolesMissing
        }
    );
    // The log line names the reason; the user's text does not.
    let logged = error.to_string();
    assert!(
        logged.starts_with("permissions could not be checked ("),
        "{logged}"
    );
    assert!(logged.ends_with(PERMISSIONS_UNKNOWN_TEXT), "{logged}");
    assert_eq!(error.culprit(), Culprit::Infra);
    assert_eq!(error.retry_class(), RetryClass::Backoff);
}

fn bytes_body() -> bytes::Bytes {
    bytes::Bytes::new()
}

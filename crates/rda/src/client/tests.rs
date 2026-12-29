use super::build::{
    hidden_text_warning, old_value_notes, own_member_warning, privileged_cache_gap,
};
use super::commands::sync_failed;
use super::*;
use crate::event::Handlers;
use crate::interaction::command::Command;
use crate::interaction::component::Component;
use rda_http::proxy::RestProxy;

fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        vars.iter()
            .find(|(found, _)| *found == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_without_a_job_worker_purges_its_store() {
    use rda_base::time::{Wall, hours, mins};
    use rda_store::Expect;

    let clock = rda_rt::test::TestClock::new(Wall::from_unix_millis(1_000_000));
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let client = builder().store(store.clone()).build().unwrap();
    let purged = client.store_to_purge().expect("no worker purges it");
    let task = tokio::spawn(run_purges(purged, Arc::new(clock.clone())));
    store
        .kv()
        .put("expires", b"x".to_vec(), Some(mins(1)), Expect::Any)
        .await
        .unwrap();
    clock.advance(mins(2)).await;
    clock.advance(hours(2)).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(store.purge_expired().await.unwrap(), 0, "already purged");
    task.abort();
    assert!(builder().build().unwrap().store_to_purge().is_none());
}

#[cfg(feature = "cache")]
#[tokio::test(start_paused = true)]
async fn a_sweep_that_panics_is_tried_again_at_its_next_turn() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rda_base::time::{Wall, hours};
    use rda_model::gateway::{DispatchEvent, EventKind};

    let asked = Arc::new(AtomicUsize::new(0));
    let policy = rda_cache::CachePolicy::default().sweep_emojis({
        let asked = Arc::clone(&asked);
        move |_| {
            asked.fetch_add(1, Ordering::Relaxed);
            panic!("the bot's filter")
        }
    });
    let cache = Arc::new(rda_cache::Cache::with_policy(policy));
    let guild = include_str!("../../../rda-model/tests/fixtures/guild_create.json");
    let emojis = r#"{"guild_id":"197038439483310086","emojis":[{"id":"12","name":"e","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}]}"#;
    for (kind, json) in [
        (EventKind::GuildCreate, guild),
        (EventKind::GuildEmojisUpdate, emojis),
    ] {
        let mut json = json.as_bytes().to_vec();
        cache.apply(&DispatchEvent::from_json(kind, &mut json).unwrap());
    }
    let clock = rda_rt::test::TestClock::new(Wall::from_unix_millis(1_000_000));
    let task = tokio::spawn(run_sweepers(cache, Arc::new(clock.clone())));
    for _ in 0..3 {
        clock.advance(hours(2)).await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }
    assert!(asked.load(Ordering::Relaxed) >= 2, "{asked:?}");
    assert!(!task.is_finished());
    task.abort();
}

#[test]
fn from_env_reads_the_dev_guild() {
    let token = || Ok(Token::new("abc.def").unwrap());
    let builder = Client::from_lookup(token(), env(&[])).unwrap();
    assert_eq!(builder.dev_guild, None);
    let builder = Client::from_lookup(token(), env(&[("RDA_DEV_GUILD", "  ")])).unwrap();
    assert_eq!(builder.dev_guild, None);
    let builder =
        Client::from_lookup(token(), env(&[("RDA_DEV_GUILD", " 81384788765712384\n")])).unwrap();
    assert_eq!(builder.dev_guild, GuildId::new(81_384_788_765_712_384));
}

#[test]
fn from_env_refuses_an_invalid_dev_guild() {
    for value in ["my-server", "0", "-5"] {
        let token = Ok(Token::new("abc.def").unwrap());
        let error = Client::from_lookup(token, env(&[("RDA_DEV_GUILD", value)])).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("RDA_DEV_GUILD"), "{message}");
        assert!(message.contains(&format!("{value:?}")), "{message}");
        assert_eq!(error.culprit(), rda_base::error::Culprit::Config);
    }
}

#[test]
fn from_env_names_the_missing_token_variable() {
    // Reads a variable no test sets; the environment is not changed.
    let token = Token::from_env_var("RDA_TEST_TOKEN_THAT_IS_NEVER_SET");
    let error = Client::from_lookup(token, env(&[("RDA_DEV_GUILD", "my-server")])).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("RDA_TEST_TOKEN_THAT_IS_NEVER_SET"),
        "{message}"
    );
    assert_eq!(error.culprit(), rda_base::error::Culprit::Config);
}

#[test]
fn views_secrets_come_from_the_variable_or_its_file() {
    let secret = "s".repeat(40);
    let lookup = |pairs: Vec<(&'static str, String)>| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        }
    };
    let key = views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET", secret.clone())]));
    assert!(key.is_ok());

    let missing =
        views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET", "  ".into())])).unwrap_err();
    assert!(
        missing.contains("set VIEW_SECRET (or VIEW_SECRET_FILE"),
        "{missing}"
    );
    let short =
        views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET", "short".into())])).unwrap_err();
    assert!(short.contains("has 5 bytes; use at least 32"), "{short}");
    assert!(
        !short.contains("short has"),
        "never shows the secret: {short}"
    );
    let both = views_key_from(
        "VIEW_SECRET",
        lookup(vec![
            ("VIEW_SECRET", secret.clone()),
            ("VIEW_SECRET_FILE", "/run/secrets/view".into()),
        ]),
    )
    .unwrap_err();
    assert!(
        both.contains("both VIEW_SECRET and VIEW_SECRET_FILE"),
        "{both}"
    );

    let path = std::env::temp_dir().join(format!("rda-view-secret-{}", std::process::id()));
    std::fs::write(&path, format!("{secret}\n")).unwrap();
    let file = path.to_string_lossy().into_owned();
    let from_file = views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET_FILE", file)]));
    std::fs::remove_file(&path).unwrap();
    assert!(from_file.is_ok());
    let unreadable = views_key_from(
        "VIEW_SECRET",
        lookup(vec![(
            "VIEW_SECRET_FILE",
            path.to_string_lossy().into_owned(),
        )]),
    )
    .unwrap_err();
    assert!(unreadable.contains("(VIEW_SECRET_FILE)"), "{unreadable}");
}

#[test]
fn the_documented_rotation_accepts_what_the_old_secret_signed() {
    use rda_rt::crypto::{CustomIdSigner, SigningKey};
    let secret = "0123456789abcdef0123456789abcdef";
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let from_env = views_key_from("VIEW_SECRET", |name| {
        (name == "VIEW_SECRET").then(|| format!("{secret}\n"))
    })
    .unwrap();
    let old = CustomIdSigner::new(from_env, Arc::clone(&clock));
    let id = old.sign("tally", b"", None).unwrap();

    let previous = SigningKey::new('A', secret.as_bytes()).unwrap();
    let new = SigningKey::new('B', &[7; 32]).unwrap();
    let rotated = CustomIdSigner::new(new, clock)
        .with_previous(previous, None)
        .unwrap();
    assert_eq!(rotated.verify(&id, b"").unwrap().body, "tally");
    let id = rotated.sign("tally", b"", None).unwrap();
    assert!(old.verify(&id, b"").is_err());
}

#[test]
fn a_views_secret_becomes_the_signer_or_a_build_problem() {
    use rda_rt::crypto::{CustomIdSigner, SigningKey};
    let key = || SigningKey::new('A', &[7; 32]).unwrap();
    let mut with_key = Client::builder(Token::new("token").unwrap());
    with_key.views_secret = Some(Ok(key()));
    let client = with_key.build().unwrap();
    assert!(client.inner.router.states().get::<CustomIdSigner>().is_ok());

    let mut broken = Client::builder(Token::new("token").unwrap());
    broken.views_secret = Some(Err("no signing key for persistent Views".to_owned()));
    let error = broken.build().unwrap_err().to_string();
    assert!(
        error.contains("no signing key for persistent Views"),
        "{error}"
    );

    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let mut twice = Client::builder(Token::new("token").unwrap())
        .custom_id_signer(CustomIdSigner::new(key(), clock));
    twice.views_secret = Some(Ok(key()));
    let error = twice.build().unwrap_err().to_string();
    assert!(error.contains("keep one"), "{error}");
}

#[cfg(feature = "cache")]
#[test]
fn privileged_cache_gaps_say_what_still_arrives() {
    let members = privileged_cache_gap(Intents::GUILD_MEMBERS).unwrap();
    assert!(members.contains("the bot's own membership"), "{members}");
    let presences = privileged_cache_gap(Intents::GUILD_PRESENCES).unwrap();
    assert!(presences.contains("voice channels"), "{presences}");
    // Each privileged intent a cache resource needs has a description.
    let policy = rda_cache::CachePolicy::default()
        .members(rda_cache::MemberPolicy::all())
        .thread_members(true)
        .presences(true);
    let required = policy.required_intents() & Intents::PRIVILEGED;
    assert!(!required.is_empty());
    for intent in required.iter() {
        assert!(privileged_cache_gap(intent).is_some(), "{intent:?}");
    }
    assert_eq!(privileged_cache_gap(Intents::MESSAGE_CONTENT), None);
}

#[cfg(feature = "cache")]
#[test]
fn handlers_whose_old_value_the_cache_never_keeps_are_named() {
    use crate::event::{GuildMemberUpdate, MessageDelete, MessageUpdate, VoiceStateUpdate};
    use rda_cache::{CachePolicy, Lru, MemberPolicy};

    let mut events = Handlers::default();
    events.add(|_: MessageUpdate| async { Ok(()) });
    events.add(|_: MessageDelete| async { Ok(()) });
    events.add(|_: GuildMemberUpdate| async { Ok(()) });
    events.add(|_: VoiceStateUpdate| async { Ok(()) });
    let notes = old_value_notes(&events, Some(&CachePolicy::default()));
    let [messages, members, voice] = notes.as_slice() else {
        panic!("one line for each reason: {notes:?}");
    };
    assert!(
        messages.contains("`MessageUpdate`, `MessageDelete`"),
        "{messages}"
    );
    assert!(messages.contains("CachePolicy::messages"), "{messages}");
    assert!(members.contains("`GuildMemberUpdate`"), "{members}");
    assert!(members.contains("CachePolicy::members"), "{members}");
    assert!(voice.contains("voice_states(true)"), "{voice}");

    let keeping = CachePolicy::default()
        .messages(Lru(10))
        .members(MemberPolicy::own().or(MemberPolicy::owner()))
        .voice_states(true);
    assert!(old_value_notes(&events, Some(&keeping)).is_empty());
    assert!(old_value_notes(&events, None).is_empty(), "cache off");
    let quiet = old_value_notes(&Handlers::default(), Some(&CachePolicy::default()));
    assert!(quiet.is_empty(), "no handlers, nothing to say");
}

#[cfg(feature = "cache")]
#[test]
fn a_policy_without_the_bots_own_member_is_warned_about() {
    use rda_cache::{CachePolicy, MemberPolicy};

    let warned = |members: MemberPolicy| {
        // The setter would add the bot's own member.
        let mut policy = CachePolicy::default();
        policy.members = members;
        own_member_warning(Some(&policy)).is_some()
    };
    assert!(warned(MemberPolicy::voice().or(MemberPolicy::owner())));
    assert!(!warned(MemberPolicy::own().or(MemberPolicy::voice())));
    assert!(!warned(MemberPolicy::own()));
    assert!(!warned(MemberPolicy::all()));
    assert!(!warned(MemberPolicy::none()), "asked for");
    assert!(own_member_warning(None).is_none());
}

fn builder() -> ClientBuilder {
    Client::builder(Token::new("token").unwrap())
}

#[test]
fn a_failed_command_sync_says_what_to_change() {
    use rda_http::commands::SyncError;
    use rda_http::error::{DiscordError, HttpError};

    let guild = GuildId::new(5);
    let refused = |status, body: &str| {
        let error = DiscordError::parse(body.as_bytes());
        SyncError::Http(HttpError::__status(
            "PUT /x",
            status,
            error,
            Default::default(),
        ))
    };
    let access = r#"{"code":50001,"message":"Missing Access"}"#;
    let error = sync_failed(refused(403, access), guild);
    assert_eq!(error.code(), "setup");
    assert_eq!(
        error.discord_code(),
        Some(50001),
        "still the request's error"
    );
    let text = error.to_string();
    assert!(
        text.contains("dev guild 5") && text.contains("`RDA_DEV_GUILD`"),
        "{text}"
    );

    let outage = sync_failed(refused(503, ""), guild);
    assert_eq!(outage.code(), "http");
    assert!(!outage.to_string().contains("RDA_DEV_GUILD"), "{outage}");
    assert_eq!(
        sync_failed(refused(403, access), None).code(),
        "missing-access"
    );
}

#[test]
fn task_and_job_contexts_get_the_outgoing_middleware() {
    use crate::middleware::{self, OutgoingMiddleware};

    let client = builder().build().unwrap();
    assert!(OutgoingMiddleware::from_states(&client.inner.router.states()).is_none());

    let client = builder()
        .middleware(middleware::outgoing(
            async |reply: crate::builders::Reply, next| next.run(reply).await,
        ))
        .build()
        .unwrap();
    assert!(OutgoingMiddleware::from_states(&client.inner.router.states()).is_some());
}

#[test]
fn build_takes_the_dev_guild_from_code_or_config_only() {
    // Without a dev guild in code or a configuration the client syncs
    // globally; `build` has no environment lookup to fall back to.
    let client = builder().build().unwrap();
    assert_eq!(client.inner.dev_guild, None);

    let guild = GuildId::new(81_384_788_765_712_384).unwrap();
    let client = builder().dev_guild(guild).build().unwrap();
    assert_eq!(client.inner.dev_guild, Some(guild));

    let config = |value: &str| {
        crate::config::Config::loader()
            .without_file()
            .env([("RDA_DEV_GUILD", value.to_owned())])
            .args(Vec::<String>::new())
            .load()
            .unwrap()
    };
    let client = builder().config(config("5")).build().unwrap();
    assert_eq!(client.inner.dev_guild, GuildId::new(5));
    let client = builder()
        .config(config("5"))
        .dev_guild(guild)
        .build()
        .unwrap();
    assert_eq!(client.inner.dev_guild, Some(guild), "the code wins");
}

#[test]
fn flag_setters_with_a_condition_match_the_plain_ones() {
    let on = builder()
        .include_own_messages_if(true)
        .allow_command_mass_delete_if(true)
        .strict_accessibility_if(true)
        .metrics_public_if(true)
        .allow_mass_identify_if(true);
    assert!(
        on.include_own_messages
            && on.settings.allow_mass_delete
            && on.settings.strict_accessibility
    );
    assert!(on.metrics_public && on.settings.allow_mass_identify);
    let off = builder()
        .include_own_messages()
        .allow_command_mass_delete()
        .strict_accessibility()
        .metrics_public()
        .allow_mass_identify()
        .include_own_messages_if(false)
        .allow_command_mass_delete_if(false)
        .strict_accessibility_if(false)
        .metrics_public_if(false)
        .allow_mass_identify_if(false);
    assert!(
        !off.include_own_messages
            && !off.settings.allow_mass_delete
            && !off.settings.strict_accessibility
    );
    assert!(!off.metrics_public && !off.settings.allow_mass_identify);
    #[cfg(feature = "cache")]
    {
        assert!(builder().preflight, "on by default");
        assert!(!builder().preflight(false).preflight);
        assert!(builder().preflight(false).preflight(true).preflight);
        assert!(builder().settings.cache_refresh);
        assert!(!builder().cache_refresh(false).settings.cache_refresh);
    }
}

struct Fake(CommandSpec);

impl Command for Fake {
    fn spec(&self) -> CommandSpec {
        self.0.clone()
    }

    fn call(
        &self,
        _: crate::interaction::IncomingInteraction,
    ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
        Box::pin(async { Ok(()) })
    }
}

struct Route(&'static str);

impl Component for Route {
    fn prefix(&self) -> &'static str {
        self.0
    }

    fn call(
        &self,
        _: crate::interaction::IncomingInteraction,
    ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
        Box::pin(async { Ok(()) })
    }
}

impl crate::interaction::modal::ModalHandler for Route {
    fn prefix(&self) -> &'static str {
        self.0
    }

    fn call(
        &self,
        _: crate::interaction::IncomingInteraction,
    ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn a_valid_setup_builds() {
    let client = builder()
        .commands((
            Fake(CommandSpec::slash("ping", "Pong")),
            Fake(CommandSpec::user("ping")),
        ))
        .components((Route("vote:"), Route("poll:")))
        .modals(Route("vote:"))
        .build()
        .unwrap();
    assert_eq!(client.commands().len(), 2, "same name, different kinds");
}

#[test]
fn build_lists_every_problem() {
    let error = builder()
        .commands((
            Fake(CommandSpec::slash("ping", "Pong")),
            Fake(CommandSpec::slash("ping", "Pong again")),
            Fake(CommandSpec::slash("Bad Name", "Invalid")),
        ))
        .components((Route("vote:"), Route("vote:yes:")))
        .build()
        .unwrap_err();
    let text = error.to_string();
    assert_eq!(error.problems().len(), 3, "{text}");
    assert!(text.contains("`ping` is registered 2 times"), "{text}");
    assert!(text.contains("`Bad Name`"), "{text}");
    assert!(text.contains("`vote:` and `vote:yes:` overlap"), "{text}");
}

#[test]
fn a_message_handler_without_message_text_is_warned_about() {
    let guilds = Intents::GUILD_MESSAGES;
    assert!(hidden_text_warning(true, guilds).is_some());
    assert!(hidden_text_warning(false, guilds).is_none());
    assert!(hidden_text_warning(true, guilds | Intents::MESSAGE_CONTENT).is_none());
    assert!(hidden_text_warning(true, Intents::DIRECT_MESSAGES).is_none());
}

#[test]
fn view_prefixes_are_refused_for_routes() {
    let error = builder()
        .components(Route("v:vote:"))
        .modals(Route("v:form:"))
        .build()
        .unwrap_err();
    let text = error.to_string();
    assert_eq!(error.problems().len(), 2, "{text}");
    assert!(
        text.contains("component prefix `v:vote:` starts with `v:`"),
        "{text}"
    );
    assert!(
        text.contains("modal prefix `v:form:` starts with `v:`"),
        "{text}"
    );
    // A prefix that only looks alike is fine.
    builder().components(Route("vote:")).build().unwrap();
}

#[test]
fn tasks_that_need_a_store_are_warned_about() {
    use crate::tasks::{TaskCtx, TaskOptions, TaskScope};
    let options = TaskOptions::every(std::time::Duration::from_secs(60));
    let run = async |_: TaskCtx| Ok(());
    let tasks = cluster_tasks("report")
        .add("plain", options.clone(), run)
        .add("single", options.scope(TaskScope::Singleton), run);
    let warning = task_store_warning(&tasks, false).unwrap();
    assert!(warning.contains("`report`, `single`"), "{warning}");
    assert_eq!(task_store_warning(&tasks, true), None);
    assert_eq!(task_store_warning(&Default::default(), false), None);
}

/// A job that does nothing.
struct Remind;

impl crate::jobs::JobHandler for Remind {
    type Payload = ();
    const NAME: &'static str = "remind";

    fn run(&self, _ctx: crate::jobs::JobCtx, (): ()) -> rda_base::rt::BoxFuture<'static, Result> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn job_functions_need_a_store() {
    let text = builder().jobs(Remind).build().unwrap_err().to_string();
    assert!(text.contains("no store to save them in"), "{text}");
}

#[test]
fn a_store_in_memory_takes_the_clock_given_to_the_client() {
    use crate::store::Store;
    let clock = || -> Arc<dyn Clock> {
        Arc::new(rda_rt::test::TestClock::new(
            rda_base::time::Wall::from_unix_millis(5),
        ))
    };
    let store = Store::in_memory();
    assert!(store.clock().wall().as_unix_millis() > 1_000_000);
    builder().store(store.clone()).build().unwrap();
    assert!(store.clock().wall().as_unix_millis() > 1_000_000);
    let client = builder().clock(clock()).store(store.clone());
    client.build().unwrap();
    assert!(store.clock().wall().as_unix_millis() < 1_000_000);

    let own = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let client = builder().clock(clock()).store(own.clone());
    client.build().unwrap();
    assert!(own.clock().wall().as_unix_millis() > 1_000_000);
}

#[test]
fn a_run_is_small_enough_for_the_stack_of_a_main_thread() {
    let client = builder().build().unwrap();
    let size = size_of_val(&client.run_until(std::future::pending()));
    assert!(size < 16 * 1024, "{size}");
}

/// `run` sends with a REST client that has the settings of the client.
#[tokio::test]
async fn the_rest_client_of_a_bot_has_its_settings() {
    async fn http(builder: ClientBuilder) -> Http {
        let runtime = TokioRuntime::new(TaskTracker::new());
        let client = builder.build().unwrap();
        let builder = client.http_builder().unwrap();
        let (http, _task) = builder.build(&runtime, Arc::clone(client.clock())).unwrap();
        http
    }
    let plain = http(builder()).await;
    assert!(!plain.strict_accessibility());
    assert!(plain.message_nonces());
    assert!(plain.dry_run().is_none());
    let changed = builder().strict_accessibility().dry_run(DryRun::new());
    let changed = http(changed.message_nonces(false)).await;
    assert!(changed.strict_accessibility());
    assert!(!changed.message_nonces());
    assert!(changed.dry_run().is_some());

    // Settings of the REST client leave those of the bot alone, and a
    // second call goes on with those of the first.
    let shared = builder().dry_run(DryRun::new());
    let shared = shared.rest(|http| http.global_limit(100).timeout(Duration::from_secs(5)));
    let shared = http(shared.rest(|http| http.global_limit_split(4))).await;
    assert_eq!(shared.global_limit(), 25);
    assert!(shared.dry_run().is_some());
    assert!(shared.message_nonces());

    // Both proxies are told apart by what arrives there first.
    for (network, wanted) in [(true, "CONNECT discord.com:443 "), (false, "GET /api/v10/")] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let builder = if network {
            let proxy = rda_http::transport::NetworkProxy::new(&address);
            builder().network_proxy(proxy.unwrap())
        } else {
            let address = format!("{address}/api/v10");
            builder().rest_proxy(RestProxy::new(address))
        };
        let http = http(builder).await;
        let request = tokio::spawn(async move { http.api().get_my_user().await });
        let (mut arrived, _) = listener.accept().await.unwrap();
        let mut head = [0; 24];
        tokio::io::AsyncReadExt::read_exact(&mut arrived, &mut head)
            .await
            .unwrap();
        let head = String::from_utf8_lossy(&head);
        assert!(head.starts_with(wanted), "{head}");
        request.abort();
    }
}

#[test]
fn job_functions_are_saved_in_the_store_given_later() {
    let store = crate::store::Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let mut builder = builder().jobs((Remind,)).store(store.clone());
    let mut problems = Vec::new();
    builder.setup.bind_jobs(&mut problems);
    assert!(problems.is_empty(), "{problems:?}");
    let jobs = builder
        .setup
        .router
        .states()
        .get::<crate::jobs::Jobs>()
        .unwrap();
    assert!(jobs.is_bound());
    assert!(jobs.is_registered("remind"));
    assert!(Arc::ptr_eq(jobs.store().kv(), store.kv()));
}

/// A cluster task that does nothing.
fn cluster_tasks(name: &str) -> crate::tasks::Tasks {
    use crate::tasks::{TaskCtx, TaskOptions, TaskScope, Tasks};
    let options = TaskOptions::every(std::time::Duration::from_secs(60)).scope(TaskScope::Cluster);
    Tasks::new().add(name, options, async |_: TaskCtx| Ok(()))
}

#[test]
fn cluster_tasks_of_the_bot_and_its_plugins_run_as_jobs() {
    use crate::jobs::Jobs;
    use crate::plugin::App;

    let store = crate::store::Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let own = cluster_tasks("clean-up");
    let jobs = Jobs::new(store.clone()).register(own.occurrences());
    let plugin = |app: &mut App| {
        let tasks = cluster_tasks("thumbnails").merge(cluster_tasks("charts"));
        app.jobs(tasks.occurrences()).tasks(tasks);
        Ok(())
    };
    // Both register the job that runs their occurrences.
    let client = builder()
        .store(store.clone())
        .jobs(jobs)
        .tasks(own)
        .plugin_fn(plugin)
        .build()
        .unwrap();
    let states = client.inner.router.states();
    let tasks = states.get::<crate::tasks::Tasks>().unwrap();
    assert_eq!(tasks.names().count(), 3);
    assert!(states.get::<Jobs>().unwrap().is_registered("rda:task"));

    // A bot that registers none still has it, with or without jobs of
    // its own.
    for builder in [builder(), builder().jobs(Remind)] {
        let client = builder
            .store(store.clone())
            .tasks(cluster_tasks("clean-up"))
            .build()
            .unwrap();
        let states = client.inner.router.states();
        assert!(states.get::<Jobs>().unwrap().is_registered("rda:task"));
    }
}

/// A View with a persistent type of the name `NAME`.
#[cfg(feature = "framework")]
#[derive(serde::Serialize, serde::Deserialize)]
struct Poll;

#[cfg(feature = "framework")]
impl crate::interaction::view::View for Poll {
    type Action = String;

    fn render(&self, _: &mut crate::interaction::view::Ui<Self>) {}

    async fn on_action(
        &mut self,
        _: crate::interaction::component::ComponentCtx,
        _: String,
    ) -> crate::error::Result {
        Ok(())
    }
}

#[cfg(feature = "framework")]
impl crate::interaction::persistent::PersistentView for Poll {
    const NAME: &'static str = "poll";
    const REMOVE_ON_EXPIRY: bool = true;
}

#[cfg(feature = "framework")]
#[test]
fn views_that_remove_their_components_need_no_registered_job() {
    use crate::interaction::persistent::PersistentViewExpiry;
    use crate::jobs::{JobHandler, Jobs};

    let store = crate::store::Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let signer = || {
        let key = rda_rt::crypto::SigningKey::new('A', &[7; 32]).unwrap();
        rda_rt::crypto::CustomIdSigner::new(key, Arc::new(RealClock::new()))
    };
    for jobs in [
        None,
        Some(Jobs::new(store.clone()).register(PersistentViewExpiry)),
    ] {
        let mut builder = builder()
            .view::<Poll>()
            .custom_id_signer(signer())
            .store(store.clone());
        if let Some(jobs) = jobs {
            builder = builder.jobs(jobs);
        }
        let client = builder.build().unwrap();
        let jobs = client.inner.router.states().get::<Jobs>().unwrap();
        assert!(jobs.is_registered(PersistentViewExpiry::NAME));
    }
    // Without a store it builds, with a warning.
    let client = builder()
        .view::<Poll>()
        .custom_id_signer(signer())
        .build()
        .unwrap();
    assert!(client.inner.router.states().get::<Jobs>().is_err());

    #[cfg(feature = "flows")]
    {
        use crate::flow::{Flow, FlowBuilder, FlowTimeouts};

        let survey = FlowBuilder::new("survey", 1).run(async |_: Flow| Ok(()));
        let client = builder()
            .flows(survey)
            .custom_id_signer(signer())
            .store(store)
            .build()
            .unwrap();
        let jobs = client.inner.router.states().get::<Jobs>().unwrap();
        assert!(jobs.is_registered(FlowTimeouts::NAME));
    }
}

#[test]
fn shutdown_waits_for_the_longest_grace_unless_told_otherwise() {
    use rda_base::time::secs;
    let default = Some(secs(5));
    assert_eq!(shutdown_allowance(None, None, None), secs(10));
    assert_eq!(shutdown_allowance(None, default, default), secs(10));
    assert_eq!(shutdown_allowance(None, default, Some(secs(30))), secs(35));
    // The runs of the tasks, and then their `after` hooks.
    assert_eq!(shutdown_allowance(None, Some(secs(20)), default), secs(40));
    assert_eq!(
        shutdown_allowance(Some(secs(3)), Some(secs(20)), Some(secs(30))),
        secs(3)
    );
}

#[tokio::test(start_paused = true)]
async fn a_panic_while_an_on_stopped_handler_is_called_stays_in_it() {
    let saved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = Arc::clone(&saved);
    let client = builder()
        .on_stopped(|_: Stopped| {
            panic!("no such state");
            #[allow(unreachable_code)]
            async {
                Ok(())
            }
        })
        .on_stopped(move |_: Stopped| {
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            async { Ok(()) }
        })
        .build()
        .unwrap();
    run_stopped(&client.inner).await;
    assert!(saved.load(std::sync::atomic::Ordering::Relaxed));
}

#[tokio::test]
async fn each_run_starts_the_background_tasks_of_the_client() {
    let client = builder().build().unwrap();
    for _ in 0..2 {
        // No route is answered: the run ends when it reads the
        // application.
        let discord = rda_test::mock::MockDiscord::new();
        let tracker = TaskTracker::new();
        let (http, _limiter) = Http::builder(Token::new("token").unwrap())
            .transport(discord.transport())
            .build(
                &TokioRuntime::new(TaskTracker::new()),
                Arc::new(RealClock::new()),
            )
            .unwrap();
        let run = client.serve(http, tracker, std::future::pending());
        run.await.unwrap_err();
        let watching = &client.inner.watching;
        assert!(!watching.load(std::sync::atomic::Ordering::Acquire));
    }
}

#[test]
fn too_many_commands_are_rejected() {
    let menus: Vec<_> = (0..16)
        .map(|i| Fake(CommandSpec::message(format!("Menu {i}"))))
        .collect();
    let mut builder = builder();
    for menu in menus {
        builder = builder.commands(menu);
    }
    let text = builder.build().unwrap_err().to_string();
    assert!(text.contains("16 message menu commands"), "{text}");
}

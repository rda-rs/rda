//! Persistent Views: state in signed custom IDs (or the store), clicks
//! that work after a restart, expiry, tampering and key rotation.

#![cfg(feature = "gateway")]

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::event::{EventCtx, MessageCreate};
use rda::ext::ChannelIdExt;
use rda::interaction::component::ComponentCtx;
use rda::interaction::ctx::Ctx;
use rda::interaction::persistent::PersistentView;
use rda::interaction::router::Router;
use rda::interaction::view::{Ui, View};
use rda::middleware::OutgoingKind;
use rda::store::Store;
use rda_base::time::{JumpKind, Wall};
use rda_http::builders::component::Component;
use rda_http::route::Method;
use rda_model::id::{ChannelId, MessageId};
use rda_model::interaction::InteractionCallbackType;
use rda_model::secret::Token;
use rda_rt::crypto::{CustomIdSigner, SigningKey};
use rda_rt::test::TestClock;
use rda_test::bot::{TestBot, TestOutcome};
use rda_test::client::{TestClient, TestGuild};
use rda_test::mock::MockResponse;
use serde::{Deserialize, Serialize};

const MESSAGE: u64 = 900;
const EDIT: &str = "/channels/{channel_id}/messages/{message_id}";
const EDITED: &str = r#"{"id": "900", "channel_id": "10", "author": {"id": "3", "username": "bot",
    "discriminator": "0"}, "content": "", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

#[derive(Serialize, Deserialize)]
struct Counter {
    count: u32,
}

impl View for Counter {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Count: {}", self.count));
        ui.buttons([("+1", "inc")]);
    }

    async fn on_action(&mut self, _ctx: ComponentCtx, action: String) -> rda::Result {
        if action == "inc" {
            self.count += 1;
        }
        Ok(())
    }
}

impl PersistentView for Counter {
    const NAME: &'static str = "counter";

    fn ttl(&self) -> Duration {
        Duration::from_secs(10 * 60)
    }
}

/// A counter whose buttons are removed when it expires.
#[derive(Serialize, Deserialize)]
struct Tally {
    count: u32,
}

impl View for Tally {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Tally: {}", self.count));
        ui.buttons([("+1", "inc")]);
    }

    async fn on_action(&mut self, _ctx: ComponentCtx, _action: String) -> rda::Result {
        self.count += 1;
        Ok(())
    }
}

impl PersistentView for Tally {
    const NAME: &'static str = "tally";
    const REMOVE_ON_EXPIRY: bool = true;

    fn ttl(&self) -> Duration {
        Duration::from_secs(10 * 60)
    }
}

/// Opens a tally
#[rda::command]
async fn tally(ctx: Ctx) -> rda::Result {
    ctx.reply_persistent_view(Tally { count: 0 }).await?;
    Ok(())
}

/// A state too large for a custom ID.
#[derive(Serialize, Deserialize)]
struct Notes {
    lines: Vec<String>,
}

impl View for Notes {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(self.lines.join("\n"));
        ui.buttons([("Add", "add")]);
    }

    async fn on_action(&mut self, _ctx: ComponentCtx, _action: String) -> rda::Result {
        self.lines.push(format!("line {}", self.lines.len() + 1));
        Ok(())
    }
}

impl PersistentView for Notes {
    const NAME: &'static str = "notes";
}

/// Opens a counter
#[rda::command]
async fn counter(ctx: Ctx) -> rda::Result {
    ctx.reply_persistent_view(Counter { count: 0 }).await?;
    Ok(())
}

/// Opens a note list anyone may add to
#[rda::command]
async fn note_list(ctx: Ctx) -> rda::Result {
    let list = Notes {
        lines: vec!["Some rather long first line of notes".to_owned(); 3],
    };
    let reply = ctx.persistent_views()?.render(&list, None).await?;
    ctx.reply(reply).await?;
    Ok(())
}

/// Sets the counter message to 99 without a click
#[rda::command]
async fn bump(ctx: Ctx) -> rda::Result {
    ctx.persistent_views()?
        .edit_message(
            &ctx,
            ChannelId::new(10).unwrap(),
            MessageId::new(MESSAGE).unwrap(),
            &Counter { count: 99 },
            None,
        )
        .await?;
    ctx.reply("Bumped").await?;
    Ok(())
}

/// A panel made of components alone, whose buttons go when it expires.
#[derive(Serialize, Deserialize)]
struct Panel {
    votes: u32,
}

impl View for Panel {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.component(Component::text(format!("Votes: {}", self.votes)));
        ui.buttons([("Vote", "vote")]);
    }

    async fn on_action(&mut self, _ctx: ComponentCtx, _action: String) -> rda::Result {
        self.votes += 1;
        Ok(())
    }
}

impl PersistentView for Panel {
    const NAME: &'static str = "panel";
    const REMOVE_ON_EXPIRY: bool = true;

    fn ttl(&self) -> Duration {
        Duration::from_secs(10 * 60)
    }
}

/// Opens a panel
#[rda::command]
async fn panel(ctx: Ctx) -> rda::Result {
    ctx.reply_persistent_view(Panel { votes: 0 }).await?;
    Ok(())
}

thread_local! {
    /// How many edits passed the outgoing middleware; each test has a
    /// thread of its own.
    static EDITS: Cell<usize> = const { Cell::new(0) };
}

struct Setup {
    clock: TestClock,
    store: Store,
}

impl Setup {
    fn new() -> Self {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        Self { clock, store }
    }

    fn signer(&self, id: char) -> CustomIdSigner {
        let secret = [u8::try_from(id).unwrap(); 32];
        CustomIdSigner::new(
            SigningKey::new(id, &secret).unwrap(),
            Arc::new(self.clock.clone()),
        )
    }

    /// A bot process: a fresh router on the shared store.
    fn bot(&self, signer: CustomIdSigner) -> TestBot {
        let store = self.store.clone();
        TestBot::new(move |router: Router| {
            router
                .state(signer)
                .state(store)
                .view::<Counter>()
                .view::<Notes>()
                .register(counter)
                .register(note_list)
                .register(bump)
                .middleware(rda::middleware::outgoing(
                    async |reply: rda::builders::Reply, next| {
                        if next.kind() == OutgoingKind::MessageEdit {
                            EDITS.with(|count| count.set(count.get() + 1));
                        }
                        next.run(reply).await
                    },
                ))
        })
    }
}

/// The custom ID of the first button of the message `outcome` sent.
fn button(outcome: &TestOutcome) -> String {
    let message = outcome.reply().and_then(|reply| reply.message()).unwrap();
    message
        .pointer("/components/0/components/0/custom_id")
        .and_then(serde_json::Value::as_str)
        .expect("the message has a button")
        .to_owned()
}

#[tokio::test(start_paused = true)]
async fn a_view_keeps_working_after_a_restart() {
    let setup = Setup::new();
    let bot = setup.bot(setup.signer('A'));
    let opened = bot.slash("counter").send().await;
    assert_eq!(opened.reply().unwrap().content(), Some("Count: 0"));
    let id = button(&opened);
    assert!(id.starts_with("P:") && id.len() <= 100, "{id}");

    let clicked = bot.click(&id, MESSAGE).send().await;
    assert_eq!(
        clicked.reply().unwrap().callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 1"));
    let id = button(&clicked);
    drop(bot);

    // A new process with the same key and store.
    let bot = setup.bot(setup.signer('A'));
    let clicked = bot.click(&id, MESSAGE).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 2"));

    // Others' clicks are turned away.
    let other = bot.click(&id, MESSAGE).user(7).send().await;
    let reply = other.reply().unwrap();
    assert!(reply.ephemeral());
    assert_eq!(reply.content(), Some("This menu isn't yours."));
}

#[tokio::test(start_paused = true)]
async fn an_expired_view_refuses_clicks() {
    let setup = Setup::new();
    let bot = setup.bot(setup.signer('A'));
    let id = button(&bot.slash("counter").send().await);

    setup
        .clock
        .jump_wall(JumpKind::Forward, Duration::from_secs(11 * 60));
    let clicked = bot.click(&id, MESSAGE).send().await;
    let reply = clicked.reply().unwrap();
    assert!(reply.ephemeral());
    assert_eq!(reply.content(), Some("This menu expired."));

    let clicked = bot.click(&id, MESSAGE).locale("de").send().await;
    assert_eq!(
        clicked.reply().unwrap().content(),
        Some("Dieses Menü ist abgelaufen.")
    );

    // A View type that is not registered (any more) counts as expired.
    let clicked = bot.click("P:zzzz:inc:n", MESSAGE).send().await;
    assert_eq!(
        clicked.reply().unwrap().content(),
        Some("This menu expired.")
    );
}

#[tokio::test(start_paused = true)]
async fn a_tampered_custom_id_is_refused() {
    let setup = Setup::new();
    let bot = setup.bot(setup.signer('A'));
    let id = button(&bot.slash("counter").send().await);

    // Another state with the original signature.
    let (body, signature) = id.rsplit_once('~').unwrap();
    let last = if body.ends_with('A') { 'B' } else { 'A' };
    let forged_state = format!("{}{last}", &body[..body.len() - 1]);
    for forged in [
        format!("{forged_state}~{signature}"),
        format!("{body}~B{}", &signature[1..]),
    ] {
        let clicked = bot.click(&forged, MESSAGE).send().await;
        let reply = clicked.reply().unwrap();
        assert!(reply.ephemeral());
        assert_eq!(reply.content(), Some("This button is no longer valid."));
    }
    // In another guild the signature does not hold either.
    let clicked = bot.click(&id, MESSAGE).guild(77).send().await;
    assert_eq!(
        clicked.reply().unwrap().content(),
        Some("This button is no longer valid.")
    );
}

#[tokio::test(start_paused = true)]
async fn a_rotated_key_still_accepts_the_previous_one() {
    let setup = Setup::new();
    let bot = setup.bot(setup.signer('A'));
    let id = button(&bot.slash("counter").send().await);
    drop(bot);

    let rotated = setup
        .signer('B')
        .with_previous(SigningKey::new('A', &[b'A'; 32]).unwrap(), None)
        .unwrap();
    let bot = setup.bot(rotated);
    let clicked = bot.click(&id, MESSAGE).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 1"));
    // The new render is signed with the new key.
    let id = button(&clicked);
    assert_eq!(id.rsplit_once('~').unwrap().1.chars().next(), Some('B'));

    // Without the previous key, old IDs no longer verify.
    let bot = setup.bot(setup.signer('C'));
    let clicked = bot.click(&id, MESSAGE).send().await;
    assert_eq!(
        clicked.reply().unwrap().content(),
        Some("This button is no longer valid.")
    );
}

#[tokio::test(start_paused = true)]
async fn a_large_state_lives_in_the_store() {
    let setup = Setup::new();
    let bot = setup.bot(setup.signer('A'));
    let opened = bot.slash("note_list").send().await;
    let id = button(&opened);
    assert!(id.contains(":add:k"), "the ID refers to a record: {id}");
    drop(bot);

    let bot = setup.bot(setup.signer('A'));
    let clicked = bot.click(&id, MESSAGE).user(8).send().await;
    let content = clicked.reply().unwrap().content().unwrap().to_owned();
    assert!(content.ends_with("\nline 4"), "{content}");
    // The record was updated in place: the old ID sees the new state.
    let clicked = bot.click(&id, MESSAGE).send().await;
    let content = clicked.reply().unwrap().content().unwrap().to_owned();
    assert!(content.ends_with("\nline 5"), "{content}");
}

#[tokio::test(start_paused = true)]
async fn a_view_message_is_rendered_again_by_its_id() {
    let setup = Setup::new();
    let bot = setup.bot(setup.signer('A'));
    bot.discord()
        .respond_always(Method::Patch, EDIT, MockResponse::json(200, EDITED));
    bot.slash("bump").send().await;
    assert_eq!(EDITS.with(Cell::get), 1, "the edit passes the middleware");

    let edits = bot.discord().calls_to(Method::Patch, EDIT);
    assert_eq!(edits.len(), 1);
    assert!(
        edits[0]
            .path_and_query
            .ends_with("/channels/10/messages/900")
    );
    let body: serde_json::Value = serde_json::from_slice(&edits[0].body).unwrap();
    assert_eq!(body["content"], "Count: 99");
    let id = body
        .pointer("/components/0/components/0/custom_id")
        .and_then(serde_json::Value::as_str)
        .unwrap();
    let clicked = bot.click(id, MESSAGE).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 100"));
}

#[tokio::test]
async fn a_client_with_persistent_views_needs_a_signer() {
    let error = Client::builder(Token::new("test.token").unwrap())
        .view::<Counter>()
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("custom_id_signer"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn an_expired_view_loses_its_buttons_when_asked_to() {
    use rda::interaction::persistent::PersistentViewExpiry;
    use rda::jobs::Jobs;
    use rda_base::time::Clock;

    let setup = Setup::new();
    let jobs = Jobs::new(setup.store.clone()).register(PersistentViewExpiry);
    let (signer, store, for_router) = (setup.signer('A'), setup.store.clone(), jobs.clone());
    let bot = TestBot::new(move |router: Router| {
        router
            .state(signer)
            .state(store)
            .state(for_router)
            .view::<Tally>()
            .register(tally)
    });
    bot.discord()
        .respond_always(Method::Patch, EDIT, MockResponse::json(200, EDITED));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::spawn(jobs.worker(bot.http().clone()).run(async move {
        let _ = stopped.await;
    }));

    let id = button(&bot.slash("tally").send().await);
    let clicked = bot.click(&id, MESSAGE).channel(10).send().await;
    let id = button(&clicked);
    // A click after five minutes renders again with a later expiry.
    setup.clock.sleep(Duration::from_secs(5 * 60)).await;
    bot.click(&id, MESSAGE).channel(10).send().await;
    setup.clock.sleep(Duration::from_secs(6 * 60)).await;
    assert!(bot.discord().calls_to(Method::Patch, EDIT).is_empty());

    setup.clock.sleep(Duration::from_secs(5 * 60)).await;
    let edits = bot.discord().calls_to(Method::Patch, EDIT);
    assert_eq!(edits.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&edits[0].body).unwrap();
    assert_eq!(body["components"], serde_json::json!([]));
    let _ = stop.send(());
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_expiry_that_fails_is_tried_again() {
    use rda::interaction::persistent::PersistentViewExpiry;
    use rda::jobs::Jobs;
    use rda_base::time::Clock;

    let setup = Setup::new();
    let jobs = Jobs::new(setup.store.clone()).register(PersistentViewExpiry);
    let (signer, store, for_router) = (setup.signer('A'), setup.store.clone(), jobs.clone());
    let bot = TestBot::new(move |router: Router| {
        router
            .state(signer)
            .state(store)
            .state(for_router)
            .view::<Tally>()
            .register(tally)
    });
    // As many answers of 500 as one run of the job tries.
    for _ in 0..3 {
        bot.discord()
            .respond(Method::Patch, EDIT, MockResponse::json(500, "{}"));
    }
    bot.discord()
        .respond_always(Method::Patch, EDIT, MockResponse::json(200, EDITED));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::spawn(jobs.worker(bot.http().clone()).run(async move {
        let _ = stopped.await;
    }));
    let id = button(&bot.slash("tally").send().await);
    bot.click(&id, MESSAGE).channel(10).send().await;
    let edits = || bot.discord().calls_to(Method::Patch, EDIT).len();
    for _ in 0..60 {
        setup.clock.sleep(Duration::from_secs(60)).await;
    }
    assert!(edits() > 3, "{} edits: the job did not run again", edits());
    let _ = stop.send(());
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_event_handler_sends_a_persistent_view() {
    const GUILD: u64 = 500;
    let signer = Setup::new().signer('A');
    let guild = TestGuild::new(GUILD).channel(20, "general");
    let bot = TestClient::start_in([guild], |client| {
        client.custom_id_signer(signer).view::<Counter>().on(
            async |message: MessageCreate, ctx: EventCtx| {
                let views = ctx.persistent_views(message.guild_id)?;
                let reply = views.render(&Counter { count: 4 }, None).await?;
                message.channel_id.send(&ctx, reply).await?;
                Ok(())
            },
        )
    })
    .await;
    bot.say(GUILD, 20, 7, "Start the count").await;
    bot.idle().await;
    let sent = bot.discord().sent_messages();
    let id = sent[0].button("+1").unwrap().custom_id.clone().unwrap();
    // Anyone in that server may click, whatever the event was about.
    let clicked = bot.click(&id, MESSAGE).guild(GUILD).user(8).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 5"));
    let elsewhere = bot.click(&id, MESSAGE).guild(GUILD + 1).send().await;
    assert!(elsewhere.reply().unwrap().ephemeral());
    bot.stop().await;
}

/// Discord refuses to take the last component off a message that has nothing
/// else.
#[tokio::test(start_paused = true)]
async fn an_expired_view_of_components_alone_is_grayed_out() {
    use rda::interaction::persistent::PersistentViewExpiry;
    use rda::jobs::Jobs;
    use rda_base::time::Clock;

    const SENT: &str = r#"{"id": "900", "channel_id": "10", "author": {"id": "3", "username": "bot",
        "discriminator": "0"}, "content": "", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0,
        "flags": 32768, "components": [{"type": 10, "id": 1, "content": "Votes: 1"},
        {"type": 1, "id": 2, "components": [
            {"type": 2, "id": 3, "style": 1, "label": "Vote", "custom_id": "P:x"}]}]}"#;

    let setup = Setup::new();
    let jobs = Jobs::new(setup.store.clone()).register(PersistentViewExpiry);
    let (signer, store, for_router) = (setup.signer('A'), setup.store.clone(), jobs.clone());
    let bot = TestBot::new(move |router: Router| {
        router
            .state(signer)
            .state(store)
            .state(for_router)
            .view::<Panel>()
            .register(panel)
    });
    bot.discord().respond(
        Method::Patch,
        EDIT,
        MockResponse::error(400, 50006, "Cannot send an empty message"),
    );
    bot.discord()
        .respond_always(Method::Get, EDIT, MockResponse::json(200, SENT));
    bot.discord()
        .respond_always(Method::Patch, EDIT, MockResponse::json(200, SENT));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::spawn(jobs.worker(bot.http().clone()).run(async move {
        let _ = stopped.await;
    }));

    let opened = bot.slash("panel").send().await;
    let sent = opened.reply().and_then(|reply| reply.sent()).unwrap();
    let id = sent.button("Vote").unwrap().custom_id.clone().unwrap();
    setup.clock.sleep(Duration::from_secs(1)).await;
    bot.click(&id, MESSAGE).channel(10).send().await;
    setup.clock.sleep(Duration::from_secs(11 * 60)).await;

    let edits = bot.discord().calls_to(Method::Patch, EDIT);
    assert_eq!(edits.len(), 2);
    let body: serde_json::Value = serde_json::from_slice(&edits[1].body).unwrap();
    assert_eq!(body["components"][0]["content"], "Votes: 1");
    let button = &body["components"][1]["components"][0];
    assert_eq!(button["label"], "Vote");
    assert_eq!(button["disabled"], true);
    let _ = stop.send(());
    worker.await.unwrap();
}

/// Posts two tallies: one for everyone, sent by hand, and one of the user.
#[rda::command]
async fn post_tallies(ctx: Ctx) -> rda::Result {
    let votes = Tally { count: 3 };
    let views = ctx.persistent_views()?;
    let channel = ChannelId::new(10).unwrap();
    let sent = channel
        .send(&ctx, views.render(&votes, None).await?)
        .await?;
    views.expire_later(&votes, channel, sent.id).await;
    ctx.reply(ctx.open_persistent_view(&votes).await?).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_view_sent_by_hand_expires_like_the_others() {
    use rda::interaction::persistent::PersistentViewExpiry;
    use rda::jobs::Jobs;
    use rda_base::time::Clock;

    let setup = Setup::new();
    let jobs = Jobs::new(setup.store.clone()).register(PersistentViewExpiry);
    let (signer, store, for_router) = (setup.signer('A'), setup.store.clone(), jobs.clone());
    let bot = TestBot::new(move |router: Router| {
        router
            .state(signer)
            .state(store)
            .state(for_router)
            .view::<Tally>()
            .register(post_tallies)
    });
    bot.discord().respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, EDITED),
    );
    bot.discord()
        .respond_always(Method::Patch, EDIT, MockResponse::json(200, EDITED));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::spawn(jobs.worker(bot.http().clone()).run(async move {
        let _ = stopped.await;
    }));

    // The answer belongs to the user who asked for it.
    let answered = bot.slash("post_tallies").send().await;
    let other = bot.click(&button(&answered), MESSAGE).user(7).send().await;
    assert!(other.reply().unwrap().ephemeral());

    setup.clock.sleep(Duration::from_secs(9 * 60)).await;
    assert!(bot.discord().calls_to(Method::Patch, EDIT).is_empty());
    setup.clock.sleep(Duration::from_secs(2 * 60)).await;
    let edits = bot.discord().calls_to(Method::Patch, EDIT);
    assert_eq!(edits.len(), 1, "only the message that was named");
    assert!(
        edits[0]
            .path_and_query
            .ends_with("/channels/10/messages/900")
    );
    let _ = stop.send(());
    worker.await.unwrap();
}

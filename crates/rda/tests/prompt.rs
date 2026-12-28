//! Confirmations and pagination started from a handler's context.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::interaction::IncomingInteraction;
use rda::interaction::ctx::Ctx;
use rda::interaction::prompt::{ConfirmAnswer, Paginator};
use rda::interaction::router::Router;
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_gateway::waiter::Registry;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";

/// The prompt's message, as Discord returns it.
const MESSAGE: &str = r#"{"id": "9", "channel_id": "10", "author": {"id": "2", "username": "a",
    "discriminator": "0"}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z",
    "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
    "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}"#;

const INVOKER: u64 = 42;
const OTHER: u64 = 7;

fn frame(clock: &dyn Clock, id: u64, user: u64, body: &str) -> InteractionFrame {
    let frame = format!(
        r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"{id}","application_id":"3",
        "token":"tok{id}","channel_id":"10","user":{{"id":"{user}","username":"u","discriminator":"0"}},{body}}}}}"#
    );
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

/// The command `name`, used by the invoking user as interaction 8.
fn command(clock: &dyn Clock, name: &str) -> InteractionFrame {
    frame(
        clock,
        8,
        INVOKER,
        &format!(r#""type":2,"data":{{"id":"4","name":"{name}","type":1}}"#),
    )
}

/// A click by `user` on the button `custom_id` of message 9.
fn click(clock: &dyn Clock, id: u64, user: u64, custom_id: &str) -> InteractionFrame {
    frame(
        clock,
        id,
        user,
        &format!(
            r#""type":3,"message":{{"id":"9"}},"data":{{"custom_id":"{custom_id}","component_type":2}}"#
        ),
    )
}

struct Setup {
    discord: MockDiscord,
    worker: InteractionWorker,
    clock: Arc<dyn Clock>,
}

/// A worker whose router runs `handler` for the command `run` and for
/// clicks on the button `ask`.
fn setup<F, Fut>(handler: F) -> Setup
where
    F: Fn(Ctx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = rda::Result> + Send + 'static,
{
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond_always(Method::Get, ORIGINAL, MockResponse::json(200, MESSAGE));
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let mut config = WorkerConfig::default();
    config.auto_defer = false;
    config.waiters = Some(Registry::new(Arc::clone(&clock)));
    let handler = Arc::new(handler);
    let route = move |interaction: IncomingInteraction| {
        let handler = Arc::clone(&handler);
        async move { handler(Ctx::new(interaction)?).await }
    };
    let router = Router::new(Arc::clone(&clock))
        .command("run", route.clone())
        .component("ask", route);
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);
    Setup {
        discord,
        worker,
        clock,
    }
}

impl Setup {
    fn run(&self) {
        self.worker.accept(command(&*self.clock, "run"));
    }

    fn click(&self, id: u64, user: u64, custom_id: &str) {
        self.worker.accept(click(&*self.clock, id, user, custom_id));
    }

    /// The bodies of the callbacks sent to interaction `id`.
    fn answers(&self, id: u64) -> Vec<String> {
        let path = format!("/interactions/{id}/tok{id}/callback");
        self.discord
            .calls_to(Method::Post, CALLBACK)
            .iter()
            .filter(|call| call.path_and_query.contains(&path))
            .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
            .collect()
    }

    /// The one callback sent to interaction `id`.
    fn answer(&self, id: u64) -> String {
        let answers = self.answers(id);
        assert_eq!(answers.len(), 1, "{answers:?}");
        answers.into_iter().next().unwrap()
    }

    /// The bodies of the edits of the command's first answer.
    fn edits(&self) -> Vec<String> {
        self.discord
            .calls_to(Method::Patch, ORIGINAL)
            .iter()
            .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
            .collect()
    }
}

async fn settle() {
    RealClock::new().sleep(Duration::from_millis(10)).await;
}

type Slot<T> = Arc<Mutex<Option<T>>>;

/// A worker whose command asks "Delete 50 messages?" and records the
/// answer.
fn confirm_setup() -> (Setup, Slot<ConfirmAnswer>) {
    let answer: Slot<ConfirmAnswer> = Slot::default();
    let setup = setup({
        let answer = Arc::clone(&answer);
        move |ctx: Ctx| {
            let answer = Arc::clone(&answer);
            async move {
                let given = ctx
                    .confirm("Delete 50 messages?")
                    .yes("Delete")
                    .danger()
                    .timeout(Duration::from_secs(30))
                    .answer()
                    .await?;
                *answer.lock().unwrap() = Some(given);
                Ok(())
            }
        }
    });
    (setup, answer)
}

#[tokio::test(start_paused = true)]
async fn a_confirmation_asks_with_two_ephemeral_buttons() {
    let (setup, _) = confirm_setup();
    setup.run();
    settle().await;
    let question = setup.answer(8);
    assert!(question.contains(r#""type":4"#), "{question}");
    assert!(question.contains("Delete 50 messages?"), "{question}");
    assert!(question.contains(r#""flags":64"#), "ephemeral: {question}");
    assert!(question.contains(r#""custom_id":"rda:confirm:8:yes""#));
    assert!(question.contains(r#""custom_id":"rda:confirm:8:no""#));
    assert!(question.contains(r#""label":"Delete""#), "{question}");
    // Red: the danger style.
    assert!(question.contains(r#""style":4"#), "{question}");
}

#[tokio::test(start_paused = true)]
async fn yes_answers_true_and_disables_the_buttons() {
    let (setup, answer) = confirm_setup();
    setup.run();
    settle().await;
    setup.click(11, INVOKER, "rda:confirm:8:yes");
    settle().await;
    assert_eq!(*answer.lock().unwrap(), Some(ConfirmAnswer::Yes));
    let update = setup.answer(11);
    assert!(update.contains(r#""type":7"#), "{update}");
    assert!(update.contains(r#""disabled":true"#), "{update}");
    assert!(update.contains("Delete 50 messages?"), "{update}");
}

#[tokio::test(start_paused = true)]
async fn a_click_that_comes_before_discord_confirms_the_question_counts() {
    let (setup, answer) = confirm_setup();
    // The question takes two seconds to send; the member sees it before.
    let slow = MockResponse::no_content().delay(Duration::from_secs(2));
    setup.discord.respond(Method::Post, CALLBACK, slow);
    setup.run();
    settle().await;
    setup.click(11, INVOKER, "rda:confirm:8:yes");
    settle().await;
    assert_eq!(*answer.lock().unwrap(), None);
    RealClock::new().sleep(Duration::from_secs(3)).await;
    assert_eq!(*answer.lock().unwrap(), Some(ConfirmAnswer::Yes));
    // The message is not asked for.
    assert!(setup.discord.calls_to(Method::Get, ORIGINAL).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_buttons_of_two_confirmations_differ() {
    let answers = Arc::new(Mutex::new(Vec::new()));
    let setup = setup({
        let answers = Arc::clone(&answers);
        move |ctx: Ctx| {
            let answers = Arc::clone(&answers);
            async move {
                for question in ["Really?", "Really really?"] {
                    let yes = ctx.confirm(question).await?;
                    answers.lock().unwrap().push(yes);
                }
                Ok(())
            }
        }
    });
    setup.discord.respond_always(
        Method::Post,
        "/webhooks/{webhook_id}/{webhook_token}",
        MockResponse::json(200, MESSAGE),
    );
    setup.run();
    settle().await;
    setup.click(11, INVOKER, "rda:confirm:8:yes");
    settle().await;
    setup.click(12, INVOKER, "rda:confirm:8:no");
    settle().await;
    assert_eq!(*answers.lock().unwrap(), [true], "the first one is over");
    setup.click(13, INVOKER, "rda:confirm:8.1:no");
    settle().await;
    assert_eq!(*answers.lock().unwrap(), [true, false]);
}

#[tokio::test(start_paused = true)]
async fn no_answers_false() {
    let (setup, answer) = confirm_setup();
    setup.run();
    settle().await;
    setup.click(11, INVOKER, "rda:confirm:8:no");
    settle().await;
    assert_eq!(*answer.lock().unwrap(), Some(ConfirmAnswer::No));
    assert!(setup.answer(11).contains(r#""type":7"#));
}

#[tokio::test(start_paused = true)]
async fn a_confirmation_nobody_answers_times_out_as_no() {
    let (setup, answer) = confirm_setup();
    setup.run();
    settle().await;
    RealClock::new().sleep(Duration::from_secs(29)).await;
    assert_eq!(*answer.lock().unwrap(), None, "still waiting");
    RealClock::new().sleep(Duration::from_secs(2)).await;
    settle().await;
    assert_eq!(*answer.lock().unwrap(), Some(ConfirmAnswer::TimedOut));
    let edits = setup.edits();
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert!(edits[0].contains("No answer in time."), "{}", edits[0]);
    assert!(edits[0].contains(r#""disabled":true"#), "{}", edits[0]);
}

#[tokio::test(start_paused = true)]
async fn someone_elses_answer_is_turned_away() {
    let (setup, answer) = confirm_setup();
    setup.run();
    settle().await;
    setup.click(11, OTHER, "rda:confirm:8:yes");
    settle().await;
    let note = setup.answer(11);
    assert!(
        note.contains("isn't yours") && note.contains(r#""flags":64"#),
        "{note}"
    );
    assert_eq!(*answer.lock().unwrap(), None, "the question stays open");
    setup.click(12, INVOKER, "rda:confirm:8:no");
    settle().await;
    assert_eq!(*answer.lock().unwrap(), Some(ConfirmAnswer::No));
}

/// More clicks by others than a prompt keeps waiting, while Discord takes
/// its time to accept the notes.
#[tokio::test(start_paused = true)]
async fn many_clicks_by_others_do_not_hide_the_answer() {
    let (setup, answer) = confirm_setup();
    setup.run();
    settle().await;
    let slow = MockResponse::no_content().delay(Duration::from_millis(500));
    setup.discord.respond_always(Method::Post, CALLBACK, slow);
    for id in 100..140 {
        setup.click(id, OTHER, "rda:confirm:8:yes");
        settle().await;
    }
    setup.click(12, INVOKER, "rda:confirm:8:yes");
    RealClock::new().sleep(Duration::from_secs(1)).await;
    assert_eq!(*answer.lock().unwrap(), Some(ConfirmAnswer::Yes));
    for id in 100..140 {
        assert!(setup.answer(id).contains("isn't yours"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_confirmation_awaited_directly_gives_a_bool() {
    let confirmed: Slot<bool> = Slot::default();
    let setup = setup({
        let confirmed = Arc::clone(&confirmed);
        move |ctx: Ctx| {
            let confirmed = Arc::clone(&confirmed);
            async move {
                let yes = ctx.confirm("Sure?").ephemeral_if(false).await?;
                *confirmed.lock().unwrap() = Some(yes);
                Ok(())
            }
        }
    });
    setup.run();
    settle().await;
    let question = setup.answer(8);
    assert!(!question.contains(r#""flags":64"#), "public: {question}");
    assert!(question.contains(r#""label":"Yes""#), "{question}");
    setup.click(11, INVOKER, "rda:confirm:8:yes");
    settle().await;
    assert_eq!(*confirmed.lock().unwrap(), Some(true));
}

/// A worker whose command and `ask` button ask "Clear the list?" in place
/// and record the result.
fn in_place_setup() -> (Setup, Slot<rda::Result<ConfirmAnswer>>) {
    let result: Slot<rda::Result<ConfirmAnswer>> = Slot::default();
    let setup = setup({
        let result = Arc::clone(&result);
        move |ctx: Ctx| {
            let result = Arc::clone(&result);
            async move {
                let given = ctx
                    .confirm("Clear the list?")
                    .timeout(Duration::from_secs(30))
                    .in_place()
                    .answer()
                    .await;
                *result.lock().unwrap() = Some(given);
                Ok(())
            }
        }
    });
    (setup, result)
}

#[tokio::test(start_paused = true)]
async fn in_place_asks_by_updating_the_clicked_message() {
    let (setup, result) = in_place_setup();
    setup.click(20, INVOKER, "ask");
    settle().await;
    let question = setup.answer(20);
    assert!(question.contains(r#""type":7"#), "an update: {question}");
    assert!(question.contains("Clear the list?"), "{question}");
    assert!(question.contains(r#""embeds":[]"#), "replaced: {question}");
    assert!(!question.contains(r#""flags":64"#), "{question}");
    assert!(question.contains(r#""custom_id":"rda:confirm:20:yes""#));

    setup.click(21, INVOKER, "rda:confirm:20:yes");
    settle().await;
    assert!(matches!(
        *result.lock().unwrap(),
        Some(Ok(ConfirmAnswer::Yes))
    ));
    let update = setup.answer(21);
    assert!(update.contains(r#""type":7"#), "{update}");
    assert!(update.contains(r#""disabled":true"#), "{update}");
    assert!(update.contains("Clear the list?"), "{update}");
}

#[tokio::test(start_paused = true)]
async fn in_place_disables_the_buttons_on_the_clicked_message_after_a_timeout() {
    let (setup, result) = in_place_setup();
    setup.click(20, INVOKER, "ask");
    settle().await;
    RealClock::new().sleep(Duration::from_secs(31)).await;
    settle().await;
    assert!(matches!(
        *result.lock().unwrap(),
        Some(Ok(ConfirmAnswer::TimedOut))
    ));
    let edits: Vec<String> = setup
        .discord
        .calls_to(Method::Patch, ORIGINAL)
        .iter()
        .filter(|call| call.path_and_query.contains("/tok20/"))
        .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
        .collect();
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert!(edits[0].contains("No answer in time."), "{}", edits[0]);
    assert!(edits[0].contains(r#""disabled":true"#), "{}", edits[0]);
}

#[tokio::test(start_paused = true)]
async fn in_place_needs_a_message_to_update() {
    let (setup, result) = in_place_setup();
    setup.run();
    settle().await;
    let result = result.lock().unwrap().take().expect("the handler ran");
    let error = result.expect_err("a slash command has no message to update");
    assert!(error.to_string().contains("message to update"), "{error}");
    let answers = setup.answers(8);
    assert!(
        answers
            .iter()
            .all(|answer| !answer.contains("Clear the list?")),
        "the question was not sent: {answers:?}"
    );
}

/// A worker whose command shows `paginator()` and records when it ends.
fn paginate_setup(
    paginator: impl Fn() -> Paginator + Send + Sync + 'static,
) -> (Setup, Slot<rda::Result>) {
    let ended: Slot<rda::Result> = Slot::default();
    let paginator = Arc::new(paginator);
    let setup = setup({
        let ended = Arc::clone(&ended);
        move |ctx: Ctx| {
            let ended = Arc::clone(&ended);
            let paginator = Arc::clone(&paginator);
            async move {
                let result = ctx.paginate(paginator()).await;
                *ended.lock().unwrap() = Some(result);
                Ok(())
            }
        }
    });
    (setup, ended)
}

fn three_pages() -> Paginator {
    Paginator::new(["page one", "page two", "page three"])
}

/// Whether the button `action` is disabled in the message `body`.
fn disabled(body: &str, action: &str) -> bool {
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    let id = format!("rda:page:8:{action}");
    let rows = body["data"]["components"].as_array().expect("components");
    let button = rows
        .iter()
        .flat_map(|row| row["components"].as_array().expect("a row").iter())
        .find(|button| button["custom_id"] == id.as_str())
        .unwrap_or_else(|| panic!("no {action}: {body}"));
    button["disabled"] == true
}

#[tokio::test(start_paused = true)]
async fn pages_turn_forward_and_back() {
    let (setup, ended) = paginate_setup(three_pages);
    setup.run();
    settle().await;
    let first = setup.answer(8);
    assert!(
        first.contains("page one") && first.contains("Page 1 of 3"),
        "{first}"
    );
    assert!(disabled(&first, "first") && disabled(&first, "previous"));
    assert!(!disabled(&first, "next") && !disabled(&first, "last"));
    assert!(
        disabled(&first, "page"),
        "the indicator is not a button to click"
    );

    setup.click(11, INVOKER, "rda:page:8:next");
    settle().await;
    let second = setup.answer(11);
    assert!(second.contains(r#""type":7"#), "{second}");
    assert!(
        second.contains("page two") && second.contains("Page 2 of 3"),
        "{second}"
    );
    assert!(!disabled(&second, "previous") && !disabled(&second, "next"));

    setup.click(12, INVOKER, "rda:page:8:last");
    settle().await;
    let last = setup.answer(12);
    assert!(
        last.contains("page three") && last.contains("Page 3 of 3"),
        "{last}"
    );
    assert!(disabled(&last, "next") && disabled(&last, "last"));

    setup.click(13, INVOKER, "rda:page:8:previous");
    settle().await;
    assert!(setup.answer(13).contains("page two"));

    setup.click(14, INVOKER, "rda:page:8:first");
    settle().await;
    assert!(setup.answer(14).contains("page one"));
    assert!(ended.lock().unwrap().is_none(), "still running");
}

#[tokio::test(start_paused = true)]
async fn a_click_past_the_ends_changes_nothing() {
    let (setup, _) = paginate_setup(three_pages);
    setup.run();
    settle().await;
    // A queued "previous" on the first page: acknowledged, no new page.
    setup.click(11, INVOKER, "rda:page:8:previous");
    settle().await;
    let answer = setup.answer(11);
    assert!(answer.contains(r#""type":6"#), "{answer}");
    setup.click(12, INVOKER, "rda:page:8:last");
    settle().await;
    setup.click(13, INVOKER, "rda:page:8:next");
    settle().await;
    assert!(setup.answer(13).contains(r#""type":6"#));
}

#[tokio::test(start_paused = true)]
async fn a_single_page_has_no_buttons() {
    let (setup, ended) =
        paginate_setup(|| Paginator::new([rda_http::builders::Embed::new().title("Only")]));
    setup.run();
    settle().await;
    let page = setup.answer(8);
    assert!(page.contains("Only"), "{page}");
    assert!(!page.contains("components"), "{page}");
    assert!(
        matches!(*ended.lock().unwrap(), Some(Ok(()))),
        "returns at once"
    );
}

#[tokio::test(start_paused = true)]
async fn no_pages_is_an_error() {
    let (setup, ended) = paginate_setup(|| Paginator::new(Vec::<String>::new()));
    setup.run();
    settle().await;
    assert!(matches!(*ended.lock().unwrap(), Some(Err(_))));
}

#[tokio::test(start_paused = true)]
async fn the_buttons_go_away_when_nobody_clicks() {
    let (setup, ended) = paginate_setup(|| three_pages().timeout(Duration::from_secs(60)));
    setup.run();
    settle().await;
    RealClock::new().sleep(Duration::from_secs(50)).await;
    setup.click(11, INVOKER, "rda:page:8:next");
    settle().await;
    // The idle time starts again with the click.
    RealClock::new().sleep(Duration::from_secs(50)).await;
    assert!(ended.lock().unwrap().is_none(), "still running");
    RealClock::new().sleep(Duration::from_secs(11)).await;
    settle().await;
    assert!(matches!(*ended.lock().unwrap(), Some(Ok(()))));
    let edits = setup.edits();
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert!(edits[0].contains(r#""components":[]"#), "{}", edits[0]);
    assert!(
        edits[0].contains("page two"),
        "the page shown stays: {}",
        edits[0]
    );
}

#[tokio::test(start_paused = true)]
async fn the_time_for_a_click_starts_when_the_page_is_shown() {
    let (setup, ended) = paginate_setup(|| {
        Paginator::lazy(3, |index| async move {
            if index > 0 {
                RealClock::new().sleep(Duration::from_millis(1500)).await;
            }
            Ok(format!("entry {index}"))
        })
        .timeout(Duration::from_secs(2))
    });
    setup.run();
    settle().await;
    setup.click(11, INVOKER, "rda:page:8:next");
    RealClock::new().sleep(Duration::from_secs(3)).await;
    assert!(setup.answer(11).contains("entry 1"));
    assert!(ended.lock().unwrap().is_none(), "still running");
    RealClock::new().sleep(Duration::from_secs(1)).await;
    assert!(matches!(*ended.lock().unwrap(), Some(Ok(()))));
}

#[tokio::test(start_paused = true)]
async fn only_the_invoker_turns_the_pages() {
    let (setup, _) = paginate_setup(three_pages);
    setup.run();
    settle().await;
    setup.click(11, OTHER, "rda:page:8:next");
    settle().await;
    let note = setup.answer(11);
    assert!(
        note.contains("isn't yours") && note.contains(r#""flags":64"#),
        "{note}"
    );
    setup.click(12, INVOKER, "rda:page:8:next");
    settle().await;
    assert!(
        setup.answer(12).contains("page two"),
        "still on page one before"
    );
}

#[tokio::test(start_paused = true)]
async fn anyone_may_turn_the_pages_when_allowed() {
    let (setup, _) = paginate_setup(|| three_pages().for_everyone());
    setup.run();
    settle().await;
    setup.click(11, OTHER, "rda:page:8:next");
    settle().await;
    assert!(setup.answer(11).contains("page two"));
}

#[tokio::test(start_paused = true)]
async fn lazy_pages_are_made_when_shown() {
    let made = Arc::new(Mutex::new(Vec::new()));
    let (setup, ended) = paginate_setup({
        let made = Arc::clone(&made);
        move || {
            let made = Arc::clone(&made);
            Paginator::lazy(100, move |index| {
                made.lock().unwrap().push(index);
                async move {
                    if index == 99 {
                        return Err(rda::Error::internal("the last page is broken"));
                    }
                    Ok(format!("entry {index}"))
                }
            })
            .start_at(5)
        }
    });
    setup.run();
    settle().await;
    let first = setup.answer(8);
    assert!(
        first.contains("entry 5") && first.contains("Page 6 of 100"),
        "{first}"
    );
    setup.click(11, INVOKER, "rda:page:8:next");
    settle().await;
    assert!(setup.answer(11).contains("entry 6"));
    assert_eq!(*made.lock().unwrap(), [5, 6]);
    // A page that cannot be made ends the pagination with its error.
    setup.click(12, INVOKER, "rda:page:8:last");
    settle().await;
    assert!(setup.answer(12).contains(r#""type":6"#), "acknowledged");
    assert!(matches!(*ended.lock().unwrap(), Some(Err(_))));
    let edits = setup.edits();
    assert!(edits[0].contains("entry 6") && edits[0].contains(r#""components":[]"#));
}

#[tokio::test(start_paused = true)]
async fn a_deleted_message_ends_the_pagination_quietly() {
    let (setup, ended) = paginate_setup(three_pages);
    setup.run();
    settle().await;
    setup.discord.respond(
        Method::Post,
        CALLBACK,
        MockResponse::error(404, 10008, "Unknown Message"),
    );
    setup.click(11, INVOKER, "rda:page:8:next");
    settle().await;
    assert!(matches!(*ended.lock().unwrap(), Some(Ok(()))));
    assert!(setup.edits().is_empty(), "nothing left to edit");
}

/// The body of the callback sent to interaction `id`, which may have files.
fn json_part(body: &str) -> serde_json::Value {
    let start = body.find('{').expect("a JSON body");
    serde_json::Deserializer::from_str(&body[start..])
        .into_iter::<serde_json::Value>()
        .next()
        .expect("a JSON body")
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn the_image_of_a_page_does_not_stay_under_the_next() {
    use rda_http::builders::Reply;
    use rda_http::builders::upload::Upload;

    let (setup, _) = paginate_setup(|| {
        Paginator::new([
            Reply::new()
                .content("a chart")
                .file(Upload::bytes("chart.png", b"chart".to_vec())),
            Reply::new().content("only text"),
        ])
    });
    setup.run();
    settle().await;
    setup.click(11, INVOKER, "rda:page:8:next");
    settle().await;
    let next = json_part(&setup.answer(11));
    assert_eq!(next["data"]["content"], "only text");
    assert_eq!(next["data"]["attachments"], serde_json::json!([]));
    // Back again, the image comes along.
    setup.click(12, INVOKER, "rda:page:8:previous");
    settle().await;
    assert!(setup.answer(12).contains("chart.png"));
}

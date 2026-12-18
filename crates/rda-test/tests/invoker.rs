//! Who used a command and where, read from the use itself (`Ctx::user`,
//! `Ctx::member`, `Ctx::id`) or looked up through the resolver
//! (`Ctx::guild`, `Ctx::channel`).

#![cfg(feature = "gateway")]

use std::sync::Arc;

use rda::cache::Cache;
use rda::interaction::ctx::{Author, Ctx, CurrentChannel, CurrentGuild};
use rda_http::route::Method;
use rda_model::channel::{Channel, ChannelType};
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::permissions::Permissions;
use rda_test::bot::TestBot;
use rda_test::mock::MockResponse;

const GUILD: u64 = 500;
const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
const DM: &str = include_str!("../../rda-model/tests/fixtures/channel_dm.json");
/// The guild, text channel and thread of the fixture.
const CACHED_GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const THREAD: u64 = 41_771_983_423_143_939;
const GET_GUILD: &str = "/guilds/{guild_id}";
const GET_CHANNEL: &str = "/channels/{channel_id}";

/// Says who used it
#[rda::command]
async fn whoami(ctx: Ctx) -> rda::Result {
    let member = match ctx.member() {
        Some(member) => format!(
            "member {} {:?}",
            member.display_name(),
            member.permissions.map(|permissions| permissions.bits())
        ),
        None => "no member".to_owned(),
    };
    ctx.reply(format!(
        "{} {} {member} {} {:?}",
        ctx.user().username,
        ctx.user().id == ctx.user_id(),
        ctx.id(),
        ctx.interaction_id().map(|id| id.get()),
    ))
    .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_user_is_read_from_a_dm_use() {
    let bot = TestBot::new(|router| router.register(whoami));

    let outcome = bot.slash("whoami").send().await;

    let content = outcome.reply().and_then(|reply| reply.content()).unwrap();
    // The first interaction a `TestBot` sends has the ID 1000.
    assert_eq!(content, "tester true no member 1000 Some(1000)");
}

#[tokio::test(start_paused = true)]
async fn the_user_and_member_are_read_from_a_guild_use() {
    let bot = TestBot::new(|router| router.register(whoami));

    let outcome = bot
        .slash("whoami")
        .guild(GUILD)
        .member_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;

    let content = outcome.reply().and_then(|reply| reply.content()).unwrap();
    let bits = Permissions::SEND_MESSAGES.bits();
    assert_eq!(
        content,
        format!("tester true member tester Some({bits}) 1000 Some(1000)")
    );
}

/// A cache that holds the fixture's guild, ready.
fn cache() -> Arc<Cache> {
    let cache = Arc::new(Cache::new());
    let ready = r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#;
    for (kind, json) in [(EventKind::Ready, ready), (EventKind::GuildCreate, FIXTURE)] {
        cache.apply(&DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap());
    }
    cache
}

/// Names the server
#[rda::command]
async fn server(ctx: Ctx) -> rda::Result {
    let guild = ctx.guild().await?;
    ctx.reply(format!("guild {}", guild.name)).await?;
    Ok(())
}

/// Names the channel
#[rda::command]
async fn here(ctx: Ctx) -> rda::Result {
    let text = match ctx.channel().await? {
        Channel::Guild(channel) => format!("channel {}", channel.name),
        Channel::Thread(thread) => format!("thread {}", thread.name),
        Channel::Dm(dm) => format!("dm {}", dm.id),
        _ => "other".to_owned(),
    };
    ctx.reply(text).await?;
    Ok(())
}

fn content(outcome: &rda_test::bot::TestOutcome) -> String {
    outcome
        .reply()
        .and_then(|reply| reply.content())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test(start_paused = true)]
async fn a_cached_guild_is_read_without_a_request() {
    let bot = TestBot::new(|router| router.state(cache()).register(server));

    let outcome = bot.slash("server").guild(CACHED_GUILD).send().await;

    assert_eq!(content(&outcome), "guild Discord Testers");
    assert!(bot.discord().calls_to(Method::Get, GET_GUILD).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_guild_the_cache_lacks_is_fetched() {
    let bot = TestBot::new(|router| router.state(cache()).register(server));
    bot.discord()
        .respond(Method::Get, GET_GUILD, MockResponse::json(200, FIXTURE));

    let outcome = bot.slash("server").guild(GUILD).send().await;

    assert_eq!(content(&outcome), "guild Discord Testers");
    let calls = bot.discord().calls_to(Method::Get, GET_GUILD);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].path_and_query.ends_with("/guilds/500"));
}

#[tokio::test(start_paused = true)]
async fn the_guild_outside_a_guild_is_a_user_error() {
    let bot = TestBot::new(|router| router.state(cache()).register(server));

    let outcome = bot.slash("server").send().await;

    assert!(content(&outcome).ends_with("This only works in a server."));
    assert!(bot.discord().calls_to(Method::Get, GET_GUILD).is_empty());
}

#[tokio::test(start_paused = true)]
async fn cached_channels_and_threads_are_read_without_a_request() {
    let bot = TestBot::new(|router| router.state(cache()).register(here));

    let channel = bot
        .slash("here")
        .guild(CACHED_GUILD)
        .channel_of_kind(TEXT, ChannelType::GuildText)
        .send()
        .await;
    let thread = bot
        .slash("here")
        .guild(CACHED_GUILD)
        .channel_of_kind(THREAD, ChannelType::PublicThread)
        .send()
        .await;

    assert_eq!(content(&channel), "channel general");
    assert_eq!(content(&thread), "thread a thread");
    assert!(bot.discord().calls_to(Method::Get, GET_CHANNEL).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_dm_channel_is_fetched() {
    let bot = TestBot::new(|router| router.state(cache()).register(here));
    bot.discord()
        .respond(Method::Get, GET_CHANNEL, MockResponse::json(200, DM));

    let outcome = bot
        .slash("here")
        .channel_of_kind(319_674_150_115_610_528, ChannelType::Dm)
        .send()
        .await;

    assert_eq!(content(&outcome), "dm 319674150115610528");
    assert_eq!(bot.discord().calls_to(Method::Get, GET_CHANNEL).len(), 1);
}

/// Names who, where and in which server
#[rda::command]
async fn where_am_i(
    ctx: Ctx,
    author: Author,
    guild: CurrentGuild,
    channel: CurrentChannel,
    #[option(desc = "A note")] note: Option<String>,
) -> rda::Result {
    let channel = match &*channel {
        Channel::Guild(channel) => channel.name.to_string(),
        _ => "other".to_owned(),
    };
    ctx.reply(format!(
        "{} {} {channel} {}",
        author.username,
        guild.name,
        note.unwrap_or_default()
    ))
    .await?;
    Ok(())
}

/// Says hello to who used it, in a server or not
#[rda::command(prefix)]
async fn hello(ctx: Ctx, author: Author, guild: Option<CurrentGuild>) -> rda::Result {
    let place = guild.map_or_else(|| "a DM".to_owned(), |guild| guild.name.to_string());
    ctx.reply(format!("{} in {place}", author.username)).await?;
    Ok(())
}

#[test]
fn extractors_are_parameters_not_options() {
    use rda::interaction::command::Command;

    assert_eq!(where_am_i.spec().validate(), Ok(()));
    let spec = where_am_i.spec().normalized().to_json();
    assert!(spec.contains("\"note\""), "{spec}");
    for name in ["author", "guild", "channel"] {
        assert!(!spec.contains(&format!("\"{name}\"")), "{spec}");
    }
}

#[tokio::test(start_paused = true)]
async fn extractors_read_the_user_guild_and_channel() {
    let bot = TestBot::new(|router| router.state(cache()).register(where_am_i));

    let outcome = bot
        .slash("where_am_i")
        .guild(CACHED_GUILD)
        .channel_of_kind(TEXT, ChannelType::GuildText)
        .option("note", "hi")
        .send()
        .await;

    assert_eq!(content(&outcome), "tester Discord Testers general hi");
    assert!(bot.discord().calls_to(Method::Get, GET_GUILD).is_empty());
    assert!(bot.discord().calls_to(Method::Get, GET_CHANNEL).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_guild_extractor_in_a_dm_stops_the_command() {
    let bot = TestBot::new(|router| router.state(cache()).register(where_am_i));

    let outcome = bot
        .slash("where_am_i")
        .channel_of_kind(319_674_150_115_610_528, ChannelType::Dm)
        .send()
        .await;

    assert!(content(&outcome).ends_with("This only works in a server."));
    assert!(outcome.reply().unwrap().ephemeral());
}

#[tokio::test(start_paused = true)]
async fn an_optional_guild_extractor_is_none_in_a_dm() {
    let bot = TestBot::new(|router| router.state(cache()).register(hello));

    let dm = bot.slash("hello").send().await;
    let guild = bot.slash("hello").guild(CACHED_GUILD).send().await;

    assert_eq!(content(&dm), "tester in a DM");
    assert_eq!(content(&guild), "tester in Discord Testers");
}

/// Says which voice channel you are in
#[rda::command(guild_only)]
async fn voice_here(ctx: Ctx) -> rda::Result {
    let channel = ctx.voice_channel().await?;
    ctx.reply(format!("You are in {channel}.")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_users_voice_channel_is_looked_up_or_explained() {
    const VOICE_STATE: &str = "/guilds/{guild_id}/voice-states/{user_id}";
    let bot = TestBot::new(|router| router.register(voice_here));
    bot.discord().respond(
        Method::Get,
        VOICE_STATE,
        MockResponse::json(
            200,
            r#"{"guild_id": "500", "channel_id": "77", "user_id": "42", "session_id": "s",
            "deaf": false, "mute": false, "self_deaf": false, "self_mute": false,
            "self_video": false, "suppress": false, "request_to_speak_timestamp": null}"#,
        ),
    );
    let out = bot.slash("voice_here").guild(GUILD).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("You are in 77."));
    let asked = bot.discord().calls_to(Method::Get, VOICE_STATE);
    assert_eq!(
        asked[0].path_and_query,
        "/api/v10/guilds/500/voice-states/42"
    );

    // discord: topics/opcodes-and-status-codes.mdx, JSON error code 10065
    // ("Unknown voice state").
    let unknown = || MockResponse::error(404, 10065, "Unknown Voice State");
    bot.discord().respond(Method::Get, VOICE_STATE, unknown());
    let out = bot.slash("voice_here").guild(GUILD).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ You are not in a voice channel.")
    );
    bot.discord().respond(Method::Get, VOICE_STATE, unknown());
    let out = bot
        .slash("voice_here")
        .guild(GUILD)
        .locale("de")
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Du bist in keinem Sprachkanal.")
    );
}

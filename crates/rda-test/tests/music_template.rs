//! The player of `rda new --template music` through a running client, with
//! voice channels that play nothing. The module is the file the template
//! writes.

#![cfg(all(feature = "voice", feature = "cache"))]
// The file is written for a binary of its own.
#![allow(unreachable_pub)]

use rda::cache::CachePolicy;
use rda::model::id::{ChannelId, GuildId};
use rda::model::permissions::Permissions;
use rda::voice::input::{self, Input};
use rda::voice::queue::Song;
use rda_test::client::{TestClient, TestGuild};
use rda_test::voice::FakeVoice;

#[path = "../../rda-cli/templates/music/player.rs.tmpl"]
mod player;

const GUILD: u64 = 100;
const LOUNGE: u64 = 30;
const GAMES: u64 = 31;
/// Listens in the lounge.
const LISTENER: u64 = 7;
/// Is in the other voice channel.
const OTHER: u64 = 8;

fn server() -> TestGuild {
    TestGuild::new(GUILD)
        .voice_channel(LOUNGE, "Lounge")
        .voice_channel(GAMES, "Games")
        .member(LISTENER)
        .member(OTHER)
}

/// A bot with the player, as the template's `main.rs` builds it.
async fn start(server: TestGuild, voice: &FakeVoice) -> TestClient {
    let voice = voice.voice();
    TestClient::start_in([server], |client| {
        client
            .voice(voice)
            .cache(CachePolicy::default().voice_states(true))
            .plugin_fn(player::plugin)
    })
    .await
}

/// What the bot answers when `user` uses the command `name`, with `station`
/// as its option if it has one.
async fn answer(bot: &TestClient, name: &str, user: u64, station: Option<&str>) -> String {
    let mut command = bot.slash(name).guild(GUILD).user(user);
    if let Some(station) = station {
        command = command.option("station", station);
    }
    let out = command.send().await;
    let reply = out.last_reply().and_then(|reply| reply.content());
    reply.expect("the bot answers").to_owned()
}

/// Starts two songs in the lounge.
async fn play_in_the_lounge(voice: &FakeVoice) {
    let (guild, lounge) = (GuildId::new(GUILD), ChannelId::new(LOUNGE));
    let calls = voice.voice();
    let call = calls.join(guild.unwrap(), lounge.unwrap()).await.unwrap();
    let song = |title: &str| {
        Song::new(title, || async {
            Ok(Input::from(input::frames([[0xF8, 0xFF, 0xFE]])))
        })
    };
    call.queue()
        .extend([song("Ode to Joy"), song("The Blue Danube")]);
    assert_eq!(voice.next_song(GUILD).await.title(), "Ode to Joy");
}

#[rda::test]
async fn only_listeners_change_what_plays() {
    let voice = FakeVoice::new();
    let bot = start(server(), &voice).await;
    bot.voice_join(GUILD, LOUNGE, LISTENER).await;
    bot.voice_join(GUILD, GAMES, OTHER).await;
    play_in_the_lounge(&voice).await;

    // Neither a skip nor a song that would take the bot away.
    for (command, station) in [
        ("skip", None),
        ("leave", None),
        ("radio", Some("Groove Salad (SomaFM)")),
    ] {
        let text = answer(&bot, command, OTHER, station).await;
        assert!(text.contains("playing for others in <#30>"), "{text}");
    }
    let text = answer(&bot, "queue", OTHER, None).await;
    assert!(text.starts_with("Now: **Ode to Joy**"), "{text}");
    let text = answer(&bot, "skip", LISTENER, None).await;
    assert_eq!(text, "Skipped **Ode to Joy**.");

    // Nobody listens any more.
    bot.voice_leave(GUILD, LISTENER).await;
    let text = answer(&bot, "leave", OTHER, None).await;
    assert_eq!(text, "Bye!");
    bot.stop().await;
}

#[rda::test]
async fn a_missing_permission_is_named_at_once() {
    let voice = FakeVoice::new();
    let may = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::CONNECT;
    let bot = start(server().bot_permissions(may), &voice).await;
    bot.voice_join(GUILD, LOUNGE, LISTENER).await;
    let station = Some("Groove Salad (SomaFM)");
    let text = answer(&bot, "radio", LISTENER, station).await;
    assert!(
        text.contains("I am missing permissions in <#30>: Speak."),
        "{text}"
    );
    bot.stop().await;
}

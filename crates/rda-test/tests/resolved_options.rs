//! Options that name a Discord object (users, members, roles, channels,
//! attachments), read from the interaction's resolved data.

use rda::interaction::command::Command;
use rda::interaction::ctx::Ctx;
use rda::interaction::resolved::{ResolvedChannel, TextChannel, Thread, VoiceChannel};
use serde_json::Value;

/// Moves a conversation
#[rda::command]
async fn move_talk(
    ctx: Ctx,
    #[option(desc = "Where to")] to: TextChannel,
    #[option(desc = "Which voice channel")] voice: Option<VoiceChannel>,
    #[option(desc = "A thread or announcement", channel_types = [public_thread, announcement])]
    other: Option<ResolvedChannel>,
    #[option(desc = "Which thread")] thread: Option<Thread>,
) -> rda::Result {
    let voice = voice.map_or_else(|| "none".to_owned(), |voice| voice.name.clone());
    let other = other.map_or_else(|| "none".to_owned(), |other| other.name);
    let thread = thread.map_or_else(|| "none".to_owned(), |thread| thread.name.clone());
    ctx.reply(format!("{} {voice} {other} {thread}", to.name))
        .await?;
    Ok(())
}

/// The options of `command`'s definition, as Discord receives them.
fn options(command: &impl Command) -> Vec<Value> {
    let spec = command.spec();
    assert_eq!(spec.validate(), Ok(()));
    let json: Value = serde_json::from_str(&spec.normalized().to_json()).unwrap();
    json["options"].as_array().cloned().unwrap_or_default()
}

#[test]
fn channel_parameters_set_the_option_type_and_channel_types() {
    let options = options(&move_talk);
    let summary: Vec<_> = options
        .iter()
        .map(|option| {
            (
                option["name"].as_str().unwrap().to_owned(),
                option["type"].as_u64().unwrap(),
                option["channel_types"].clone(),
                option.get("required").is_some(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("to".to_owned(), 7, serde_json::json!([0, 5]), true),
            ("voice".to_owned(), 7, serde_json::json!([2, 13]), false),
            ("other".to_owned(), 7, serde_json::json!([11, 5]), false),
            (
                "thread".to_owned(),
                7,
                serde_json::json!([11, 12, 10]),
                false
            ),
        ]
    );
}

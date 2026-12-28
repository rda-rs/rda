//! What must hold for any text a user writes. Shared by `hostile_text.rs`
//! and the fuzz target `text`.

use std::time::Duration;

use rda_model::format::{self, Mention};
use rda_model::id::{ChannelId, EmojiId, RoleId, UserId};
use rda_model::timestamp::Timestamp;
use rda_model::utils::args::{Args, CustomEmoji, InviteCode, MessageLink, find_trigger};

/// Reads `data` with every parser for user text. The first bytes choose how
/// the arguments are read.
pub(crate) fn check(data: &[u8]) {
    let (steps, text) = data.split_at(data.len().min(4));
    let Ok(text) = std::str::from_utf8(text) else {
        return;
    };
    arguments(steps, text);
    let _ = find_trigger(text, &["!", "?!", ""], UserId::new(5));
    // What is recognized is recognized again in the form RDA writes it.
    if let Some(link) = MessageLink::parse(text) {
        let written = link.to_string();
        assert_eq!(MessageLink::parse(&written), Some(link), "{written}");
    }
    if let Some(code) = InviteCode::parse(text) {
        assert_eq!(InviteCode::parse(&code.url()), Some(code));
    }
    for (range, code) in InviteCode::find_all(text) {
        assert_eq!(InviteCode::parse(&text[range]), Some(code), "{text:?}");
    }
    if let Ok(time) = Timestamp::parse(text) {
        assert_eq!(Timestamp::parse(&time.to_string()), Ok(time), "{text}");
    }
    let _ = rda_model::image_hash::ImageHash::parse(text);
    formatting(text);
}

fn arguments(steps: &[u8], text: &str) {
    let Ok(mut args) = Args::new(text) else {
        return;
    };
    // Every step reads something or fails, so this ends; the count catches
    // one that does neither.
    for count in 0..text.len() + steps.len() + 2 {
        if args.is_empty() {
            assert!(args.remaining().trim().is_empty(), "{text:?}");
            return;
        }
        let before = args.remaining().len();
        let step = steps.get(count % steps.len().max(1)).copied().unwrap_or(0);
        let failed = match step % 12 {
            0 => args.token().is_err(),
            1 => args.parse::<i64>().is_err(),
            2 => args.parse::<UserId>().is_err(),
            3 => args.optional::<ChannelId>().is_err() | args.string().is_err(),
            4 => args.greedy::<RoleId>().is_err() | args.string().is_err(),
            5 => args.code_block().is_err(),
            6 => args.key_value().is_err() | args.string().is_err(),
            7 => args.parse::<Duration>().is_err(),
            8 => args.parse::<CustomEmoji>().is_err(),
            9 => args.parse::<Mention>().is_err(),
            10 => args.parse::<EmojiId>().is_err(),
            _ => args.parse::<f64>().is_err(),
        };
        assert!(args.remaining().len() <= before, "{text:?}");
        if failed {
            return;
        }
        assert!(
            args.remaining().len() < before,
            "step {step} read nothing of {text:?}"
        );
    }
    panic!("the arguments of {text:?} never end");
}

fn formatting(text: &str) {
    let _ = format::strip_markdown(text);
    let block = format::code_block("rs", text);
    let inside = &block["```rs\n".len()..block.len() - "```".len()];
    assert!(!inside.contains("```"), "{text:?}");
    let _ = format::isolate(text);
    let mentions = format::escape_mentions(text);
    for mention in ["@everyone", "@here"] {
        assert!(!mentions.contains(mention), "{text:?}");
    }
    let _ = format::escape_markdown(text);
    for part in format::split_message(text, 32) {
        assert!(part.chars().count() <= 32, "{part:?} of {text:?}");
    }
}

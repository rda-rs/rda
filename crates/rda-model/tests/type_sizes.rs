//! The sizes of types that programs hold many of, or move through many
//! `async` calls.

use rda_model::channel::Thread;
use rda_model::gateway::MessageCreate;
use rda_model::invite::GuildInvite;
use rda_model::message::{BasicMessage, Message, MessageAttachment, SearchMessage};
use rda_model::scheduled_event::ScheduledEvent;

/// An ordinary value has none of the large rare parts, so it must not carry
/// room for them.
#[test]
fn common_types_stay_small() {
    for (name, size, limit) in [
        ("Message", size_of::<Message>(), 1200),
        ("BasicMessage", size_of::<BasicMessage>(), 1200),
        ("SearchMessage", size_of::<SearchMessage>(), 1200),
        ("MessageCreate", size_of::<MessageCreate>(), 1500),
        ("MessageAttachment", size_of::<MessageAttachment>(), 500),
        ("Thread", size_of::<Thread>(), 500),
        ("GuildInvite", size_of::<GuildInvite>(), 1600),
        ("ScheduledEvent", size_of::<ScheduledEvent>(), 1000),
    ] {
        assert!(size <= limit, "{name} is {size} bytes, over {limit}");
    }
}

//! Times of gateway events that are numbers instead of ISO 8601 text, read in
//! the unit Discord documents for each.

use crate::timestamp::Timestamp;

impl crate::gateway::TypingStart {
    /// When the user started typing: [`timestamp`](Self::timestamp) as a
    /// [`Timestamp`]. `None` only for a number outside the years 0000 to
    /// 9999.
    // discord: developers/events/gateway-events.mdx, "Typing Start": "Unix
    // time (in seconds)".
    pub const fn started_at(&self) -> Option<Timestamp> {
        Timestamp::from_unix_secs(self.timestamp)
    }
}

impl crate::gateway::Activity {
    /// When the activity was added to the user's session:
    /// [`created_at`](Self::created_at) as a [`Timestamp`]. `None` only for
    /// a number outside the years 0000 to 9999.
    ///
    /// When the user started what the activity shows (the "elapsed" time in
    /// the client) is in [`timestamps`](Self::timestamps).
    // discord: developers/events/gateway-events.mdx, "Activity Structure":
    // "Unix timestamp (in milliseconds)".
    pub const fn created_time(&self) -> Option<Timestamp> {
        Timestamp::from_unix_millis(self.created_at)
    }
}

impl crate::gateway::ActivityTimestamps {
    /// When the activity started: [`start`](Self::start) as a
    /// [`Timestamp`]. `None` when Discord sent no start, or a number outside
    /// the years 0000 to 9999: applications set these times themselves.
    // discord: developers/events/gateway-events.mdx, "Activity Timestamps":
    // "Unix time (in milliseconds)".
    pub fn start_time(&self) -> Option<Timestamp> {
        self.start.and_then(Timestamp::from_unix_millis)
    }

    /// When the activity ends: [`end`](Self::end) as a [`Timestamp`]. `None`
    /// when Discord sent no end, or a number outside the years 0000 to 9999.
    pub fn end_time(&self) -> Option<Timestamp> {
        self.end.and_then(Timestamp::from_unix_millis)
    }
}

impl crate::gateway::VoiceChannelStartTimeUpdate {
    /// When the current call started:
    /// [`voice_start_time`](Self::voice_start_time) as a [`Timestamp`].
    /// `None` when the call ended.
    // discord: developers/events/gateway-events.mdx, "Voice Channel Start
    // Time Update": "Unix timestamp (in seconds)".
    pub fn voice_started_at(&self) -> Option<Timestamp> {
        self.voice_start_time.and_then(Timestamp::from_unix_secs)
    }
}

impl crate::gateway::ChannelInfoChannel {
    /// When the current call in the channel started:
    /// [`voice_start_time`](Self::voice_start_time) as a [`Timestamp`].
    /// `None` when no call is running.
    pub fn voice_started_at(&self) -> Option<Timestamp> {
        self.voice_start_time.and_then(Timestamp::from_unix_secs)
    }
}

#[cfg(test)]
mod tests {
    use crate::timestamp::Timestamp;

    #[test]
    fn number_fields_read_in_the_unit_discord_uses() {
        fn read<T: crate::json::DeserializeOwned>(json: &str) -> T {
            serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}: {json}"))
        }
        let time = |time: Option<Timestamp>| time.map(Timestamp::as_unix_millis);

        let typing: crate::gateway::TypingStart =
            read(r#"{"channel_id": "1", "user_id": "2", "timestamp": 1700000000}"#);
        assert_eq!(time(typing.started_at()), Some(1_700_000_000_000));
        let activity: crate::gateway::Activity = read(
            r#"{"name": "a", "type": 0, "created_at": 1700000000001,
                "timestamps": {"start": 1700000000002, "end": 9223372036854775807}}"#,
        );
        assert_eq!(time(activity.created_time()), Some(1_700_000_000_001));
        let times = activity.timestamps.unwrap();
        assert_eq!(time(times.start_time()), Some(1_700_000_000_002));
        assert_eq!(times.end_time(), None);
        let mut call: crate::gateway::VoiceChannelStartTimeUpdate =
            read(r#"{"id": "1", "guild_id": "2", "voice_start_time": 1700000000}"#);
        assert_eq!(time(call.voice_started_at()), Some(1_700_000_000_000));
        call.voice_start_time = None;
        assert_eq!(call.voice_started_at(), None);
        let channel: crate::gateway::ChannelInfoChannel =
            read(r#"{"id": "1", "voice_start_time": 1700000000}"#);
        assert_eq!(time(channel.voice_started_at()), Some(1_700_000_000_000));
    }
}

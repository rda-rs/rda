//! The close codes of the gateway: why Discord ended a connection.

/// Defines the close codes with their numbers.
macro_rules! close_codes {
    ($($(#[$doc:meta])* $name:ident = $code:literal,)*) => {
        /// Why Discord closed a gateway connection.
        ///
        /// RDA connects again on its own where that helps, so a bot needs the
        /// code only to log or count it.
        ///
        /// # Examples
        ///
        /// ```
        /// use rda_model::gateway::GatewayCloseCode;
        ///
        /// let code = GatewayCloseCode::from_value(4014);
        /// assert_eq!(code, GatewayCloseCode::DisallowedIntents);
        /// assert!(!code.can_reconnect());
        /// assert!(GatewayCloseCode::from_value(1006).can_reconnect());
        /// ```
        // discord: developers/topics/opcodes-and-status-codes.mdx, "Gateway
        // Close Event Codes".
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum GatewayCloseCode {
            $($(#[$doc])* $name,)*
            /// Another code: one of the WebSocket protocol, such as 1000 or
            /// 1001, or one this version of RDA does not know.
            Other(u16),
        }

        impl GatewayCloseCode {
            /// The code for Discord's number.
            pub const fn from_value(code: u16) -> Self {
                match code {
                    $($code => Self::$name,)*
                    other => Self::Other(other),
                }
            }

            /// Discord's number for the code.
            pub const fn value(self) -> u16 {
                match self {
                    $(Self::$name => $code,)*
                    Self::Other(code) => code,
                }
            }
        }
    };
}

close_codes! {
    /// 4000: Discord does not know what went wrong.
    UnknownError = 4000,
    /// 4001: an opcode Discord does not know, or an invalid payload for one.
    UnknownOpcode = 4001,
    /// 4002: a payload Discord could not read.
    DecodeError = 4002,
    /// 4003: something was sent before the connection identified itself, or
    /// the session was ended.
    NotAuthenticated = 4003,
    /// 4004: the bot token is wrong.
    AuthenticationFailed = 4004,
    /// 4005: the connection identified itself twice.
    AlreadyAuthenticated = 4005,
    /// 4007: a session was resumed at a place that does not exist.
    InvalidSequence = 4007,
    /// 4008: too much was sent too quickly.
    RateLimited = 4008,
    /// 4009: the session timed out; a new one starts.
    SessionTimedOut = 4009,
    /// 4010: the shard number is wrong.
    InvalidShard = 4010,
    /// 4011: the bot is in too many servers for one connection and needs
    /// more shards.
    ShardingRequired = 4011,
    /// 4012: the API version does not exist.
    InvalidApiVersion = 4012,
    /// 4013: an intent that does not exist.
    InvalidIntents = 4013,
    /// 4014: a privileged intent that is not turned on for the application in
    /// the Developer Portal.
    DisallowedIntents = 4014,
}

impl GatewayCloseCode {
    /// Whether a new connection can work without a change to the bot or its
    /// settings. For a code this version of RDA does not know it says `true`,
    /// as Discord asks to stop only for the ones it lists.
    pub const fn can_reconnect(self) -> bool {
        !matches!(
            self,
            Self::AuthenticationFailed
                | Self::InvalidShard
                | Self::ShardingRequired
                | Self::InvalidApiVersion
                | Self::InvalidIntents
                | Self::DisallowedIntents
        )
    }
}

/// The number, such as `4014`.
impl std::fmt::Display for GatewayCloseCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value().fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::GatewayCloseCode;

    #[test]
    fn every_number_reads_back() {
        for code in 3990..4020 {
            assert_eq!(GatewayCloseCode::from_value(code).value(), code);
        }
        assert_eq!(
            GatewayCloseCode::from_value(4006),
            GatewayCloseCode::Other(4006)
        );
        assert_eq!(GatewayCloseCode::RateLimited.to_string(), "4008");
    }

    #[test]
    fn only_the_codes_discord_lists_stop_the_bot() {
        let stops: Vec<u16> = (3990..4020)
            .filter(|&code| !GatewayCloseCode::from_value(code).can_reconnect())
            .collect();
        assert_eq!(stops, [4004, 4010, 4011, 4012, 4013, 4014]);
    }
}

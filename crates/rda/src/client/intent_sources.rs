//! Who asked for each privileged intent: handlers add the intents they
//! need by themselves, so the start-up log and the error about an intent
//! that is not enabled name the code behind it.

use rda_model::gateway::Intents;

/// The intents asked for so far, each with a description of who did.
#[derive(Clone, Debug, Default)]
pub(crate) struct IntentSources(Vec<(Intents, String)>);

impl IntentSources {
    /// Records that `source` asked for `intents`. Only privileged intents
    /// are kept: the others need nothing from the user.
    pub(crate) fn add(&mut self, intents: Intents, source: impl Into<String>) {
        let privileged = intents & Intents::PRIVILEGED;
        let source = source.into();
        let known = self
            .0
            .iter()
            .any(|(known, by)| *known == privileged && *by == source);
        if !privileged.is_empty() && !known {
            self.0.push((privileged, source));
        }
    }

    /// Adds everything `other` recorded.
    pub(crate) fn extend(&mut self, other: &Self) {
        for (intents, source) in &other.0 {
            self.add(*intents, source.clone());
        }
    }

    /// The privileged intents of `intents` with who asked for them, such as
    /// ``GUILD_MEMBERS (the `GuildMemberAdd` handler)``.
    pub(crate) fn describe(&self, intents: Intents) -> Vec<String> {
        (intents & Intents::PRIVILEGED)
            .iter_names()
            .map(|(name, intent)| {
                let sources: Vec<&str> = self
                    .0
                    .iter()
                    .filter(|(asked, _)| asked.contains(intent))
                    .map(|(_, source)| source.as_str())
                    .collect();
                if sources.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name} ({})", sources.join(", "))
                }
            })
            .collect()
    }
}

/// The line logged before connecting: every intent, and who asked for the
/// privileged ones.
pub(super) fn start_up_line(intents: Intents, sources: &IntentSources) -> String {
    let names: Vec<&str> = intents.iter_names().map(|(name, _)| name).collect();
    let names = if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    };
    let privileged = sources.describe(intents);
    if privileged.is_empty() {
        format!("gateway intents: {names}; none of them is privileged")
    } else {
        format!(
            "gateway intents: {names}; privileged: {}",
            privileged.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privileged_intents_name_who_asked_for_them() {
        let mut sources = IntentSources::default();
        sources.add(Intents::GUILDS | Intents::GUILD_MEMBERS, "`intents(..)`");
        sources.add(Intents::GUILD_MEMBERS, "the `GuildMemberAdd` handler");
        sources.add(Intents::GUILD_MEMBERS, "the `GuildMemberAdd` handler");
        sources.add(Intents::GUILD_MESSAGES, "the `MessageCreate` handler");
        assert_eq!(
            start_up_line(
                Intents::GUILDS | Intents::GUILD_MEMBERS | Intents::GUILD_MESSAGES,
                &sources
            ),
            "gateway intents: GUILDS, GUILD_MEMBERS, GUILD_MESSAGES; privileged: GUILD_MEMBERS \
             (`intents(..)`, the `GuildMemberAdd` handler)"
        );
        assert_eq!(
            start_up_line(Intents::GUILDS, &sources),
            "gateway intents: GUILDS; none of them is privileged"
        );
    }
}

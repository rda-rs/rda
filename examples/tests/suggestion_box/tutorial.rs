//! The test on the guide's page about testing. `tests/suggestion_box.rs`
//! includes it.

#[cfg(test)]
mod tests {
    use super::*;
    use rda_test::bot::TestBot;

    #[rda::test]
    async fn a_moderator_approves_an_idea() -> Result {
        let bot = TestBot::new(|router| {
            router
                .register(suggest)
                .register_component(approve)
                .register_component(reject)
                .register_modal(rejected)
        });
        // User 7 sends an idea in the server 1.
        let out = bot
            .slash("suggest")
            .guild(1)
            .user(7)
            .option("idea", "A pet channel")
            .send()
            .await;
        let idea = out.reply().unwrap().sent().unwrap();
        assert_eq!(idea.button_labels(), ["Approve", "Reject"]);

        // User 8, a moderator, clicks on "Approve".
        let out = bot
            .click("approve:7", 900)
            .guild(1)
            .user(8)
            .member_permissions(Permissions::MANAGE_GUILD)
            .send()
            .await;
        let text = out.responses()[0].message().unwrap()["content"].to_string();
        assert!(text.contains("approved the idea of <@7>"), "{text}");
        Ok(())
    }
}

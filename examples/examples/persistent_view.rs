//! A persistent View: a message with buttons whose state outlives a restart.
//! `/meetup` posts a list that everyone can join and leave.
//!
//! The buttons are signed, so that nobody can make up a click. `VIEW_SECRET`
//! is the key: at least 32 random characters, such as the output of
//! `openssl rand -base64 48`, and the same at every start.
//!
//! ```text
//! VIEW_SECRET=... RDA_TOKEN=... cargo run -p rda-examples --example persistent_view
//! ```

use rda::model::format::safe;
use rda::prelude::*;

/// A meetup and who comes. The bot saves it, so keep its form compatible:
/// give fields added later `#[serde(default)]`.
#[derive(serde::Serialize, serde::Deserialize)]
struct Meetup {
    what: String,
    going: Vec<UserId>,
}

// Without `state_in_kv`, a small state is kept in the buttons alone and needs
// no store. In the store, no click is lost when several people click at once.
#[view(persistent, name = "meetup", state_in_kv)]
impl Meetup {
    fn render(&self, ui: &mut Ui<Self>) {
        let going: Vec<String> = self
            .going
            .iter()
            .map(|user| user.mention().to_string())
            .collect();
        ui.content(format!(
            "**{}**\nGoing ({}): {}",
            safe(&self.what),
            going.len(),
            going.join(", ")
        ));
        ui.button("I'm in", Self::join)
            .button("I can't", Self::leave);
    }

    // The message shows the new state after every action.
    #[action]
    async fn join(&mut self, ctx: ComponentCtx) -> Result {
        let user = ctx.user_id();
        if !self.going.contains(&user) {
            ensure!(self.going.len() < 50, "All 50 places are taken.");
            self.going.push(user);
        }
        Ok(())
    }

    #[action]
    async fn leave(&mut self, ctx: ComponentCtx) -> Result {
        let user = ctx.user_id();
        self.going.retain(|&other| other != user);
        Ok(())
    }

    /// How long the buttons work after the last click.
    fn ttl(&self) -> Duration {
        days(60)
    }
}

/// Asks who comes to a meetup
#[command(guild_only)]
async fn meetup(
    ctx: Ctx,
    #[option(desc = "What, when and where", max_length = 200)] what: String,
) -> Result {
    let going = Vec::new();
    ctx.reply_persistent_view(Meetup { what, going })
        // Otherwise only the user of the command could click.
        .anyone()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(meetup)
        // Clicks on old messages find the View through this.
        .view::<Meetup>()
        .views_secret_from_env("VIEW_SECRET")
        // One file on disk, opened by one process at a time.
        .store(Store::local("data/meetups.redb")?)
        .run()
        .await
}

# Role menu

`/role-menu` posts a select menu with up to four roles. Members pick the
roles they want; the bot adds the picked roles they lack and removes the
offered roles they unpicked. The menu keeps working after the bot
restarts, without a database.

**Needs:** no intents. The bot needs **Manage Roles**, and every offered
role must be **below the bot's highest role**: Discord lets a bot give out
only roles under its own. `/role-menu` is shown by default to members with
Manage Roles (`default_permissions`); server admins can change that in
Server Settings › Integrations.

<!-- file: examples/examples/cookbook_role_menu.rs -->
```rust
//! Cookbook: a role menu. `/role-menu` posts a select menu of up to four
//! roles; members pick the roles they want, and the bot adds and removes
//! roles to match. The menu keeps working after a restart.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_role_menu
//! ```

use std::sync::Arc;

use rda::helpers::roles::check_role_choice;
use rda::interaction::component::IdSegment;
use rda::prelude::*;

/// The roles of one menu, carried in the menu's custom ID, so a click
/// needs no database and works after a restart.
struct MenuRoles(Vec<RoleId>);

impl IdSegment for MenuRoles {
    // Four IDs of up to 20 digits and three dots: the custom ID stays
    // within Discord's 100 characters.
    const MAX_LEN: usize = 4 * 20 + 3;

    fn write(&self, out: &mut String) {
        let ids: Vec<String> = self.0.iter().map(|id| id.to_string()).collect();
        out.push_str(&ids.join("."));
    }

    fn parse(text: &str) -> Option<Self> {
        let ids = text.split('.').map(|id| id.parse().ok());
        Some(Self(ids.collect::<Option<Vec<_>>>()?))
    }
}

/// Posts a menu where members pick their own roles
#[command(
    name = "role-menu",
    guild_only,
    default_permissions = MANAGE_ROLES,
    bot_permissions = MANAGE_ROLES,
)]
async fn role_menu(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "A role to offer")] first: Role,
    #[option(desc = "A role to offer")] second: Option<Role>,
    #[option(desc = "A role to offer")] third: Option<Role>,
    #[option(desc = "A role to offer")] fourth: Option<Role>,
) -> Result {
    let mut roles: Vec<Role> = Vec::new();
    for role in [Some(first), second, third, fourth].into_iter().flatten() {
        // Discord refuses a menu that has the same option twice.
        if roles.iter().any(|chosen| chosen.id == role.id) {
            continue;
        }
        // Only roles that the bot can give, and that the member who posts the
        // menu could give too: anyone may pick from it, they as well.
        check_role_choice(&ctx, &cache, role.id)?;
        roles.push(role);
    }
    let ids = MenuRoles(roles.iter().map(|role| role.id).collect());
    let menu = Select::string(pick_roles::id(ids))
        .options(
            roles
                .iter()
                .map(|role| SelectOption::new(role.name.to_string(), role.id.to_string())),
        )
        .placeholder("Pick your roles")
        // Picking none removes all of them.
        .min(0)
        .max(roles.len() as u8);
    ctx.reply("Choose the roles you want:")
        .component(Component::row([menu]))
        .await?;
    Ok(())
}

/// A member changed their choice in a role menu.
#[component("roles:{offered}")]
async fn pick_roles(
    ctx: ComponentCtx,
    offered: MenuRoles,
    Selected(picked): Selected<RoleId>,
) -> Result {
    let guild = ctx.guild_id()?;
    let user = ctx.user_id();
    let member = ctx
        .interaction()
        .member()
        .or_user("This menu only works in a server.")?;
    let (mut added, mut removed) = (0, 0);
    for role in offered.0 {
        let has = member.has_role(role);
        let wants = picked.contains(&role);
        if wants && !has {
            guild.add_role(&ctx, user, role).reason("Role menu").await?;
            added += 1;
        } else if has && !wants {
            guild
                .remove_role(&ctx, user, role)
                .reason("Role menu")
                .await?;
            removed += 1;
        }
    }
    ctx.reply(format!("Done: {added} added, {removed} removed."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(role_menu)
        .components(pick_roles)
        .run()
        .await
}
```

Notes:

- The handler is routed by the custom ID template `roles:{offered}`, and
  the menu's roles travel in the custom ID itself through a small
  `IdSegment` type. Nothing lives in memory, so a restart changes nothing.
  Discord's custom IDs hold up to 100 characters, which fits four role IDs;
  the macro checks the bound at compile time from `MAX_LEN`. For more
  roles, post several menus, or keep the list in a
  [store](settings.md#a-store) and put only its key in the custom ID.
- The member's current roles come with the click
  (`ctx.interaction().member()`), so no request is needed to compare.
  `GuildIdExt::add_role` and `remove_role` send one change each, with the
  reason in the audit log.
- `check_role_choice` refuses roles that nobody can give, that are not
  below the bot's highest role, or that the member who runs the command
  could not give. Without it, a moderator could post a menu with a role
  above their own and pick it.
- If the bot's role is moved below an offered role later, Discord refuses
  the change; the user then sees RDA's "Something went wrong" message and
  the error is in your logs. Move the bot's role above the offered roles.
- If a role is deleted, its option stays in old menus and the change
  fails; post a new menu.

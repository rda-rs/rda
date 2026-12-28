//! Cookbook: a role menu. `/role-menu` posts a select menu of up to four
//! roles; members pick the roles they want, and the bot adds and removes
//! roles to match. The menu keeps working after a restart.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_role_menu
//! ```

use rda::helpers::roles::check_role_choice;
use rda::interaction::component::IdList;
use rda::prelude::*;

/// The most roles one menu offers.
const MAX_ROLES: usize = 4;

/// Posts a menu where members pick their own roles
#[command(
    name = "role-menu",
    guild_only,
    default_permissions = MANAGE_ROLES,
    bot_permissions = MANAGE_ROLES,
)]
async fn role_menu(
    ctx: Ctx,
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
        check_role_choice(&ctx, role.id).await?;
        roles.push(role);
    }
    // The menu's custom ID carries its roles, so a click needs no database.
    let offered: IdList<RoleId, MAX_ROLES> =
        IdList::new(roles.iter().map(|role| role.id)).or_user("That is too many roles.")?;
    let menu = Select::string(pick_roles::id(offered))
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
    offered: IdList<RoleId, MAX_ROLES>,
    Selected(picked): Selected<RoleId>,
) -> Result {
    let guild = ctx.guild_id()?;
    let user = ctx.user_id();
    let member = ctx
        .interaction()
        .member()
        .or_user("This menu only works in a server.")?;
    let (mut added, mut removed) = (0, 0);
    for role in offered.into_vec() {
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

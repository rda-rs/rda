# Create your app

Every bot belongs to an *application* in Discord's Developer Portal. You
create it once, copy the bot's token and invite the bot to a server. This
takes about five minutes and needs no code.

You need: a Discord account and a server you manage. A private test server
is best: click **+** in Discord's server list to make one.

## 1. Create the application

1. Open the [Developer Portal](https://discord.com/developers/applications)
   and click **New Application**.
2. Give it a name. Users see this name.

## 2. Copy the token

On the **Bot** page, under **Token**, click **Reset Token** and copy the
token. Discord shows it only once; if you lose it, reset it again.

> **The token is the bot's password.** Anyone who has it can act as your
> bot. Never put it in your code, in Git, in a chat or in a screenshot. If
> it leaks, reset it on the same page right away: the old token stops
> working.

## 3. Invite the bot

Put your application ID (from the **General Information** page) into this
link and open it:

```text
https://discord.com/oauth2/authorize?client_id=YOUR_APPLICATION_ID&scope=bot+applications.commands&permissions=3072
```

Pick your test server and confirm. The bot appears in the member list,
offline for now.

`permissions=3072` asks for View Channels and Send Messages, which is all
this tutorial needs. You can
[give the bot more](how-do-i.md#give-the-bot-a-permission) later.

## Privileged intents

You can skip this for now. Some data is switched off until you turn it on,
on the **Bot** page under **Privileged Gateway Intents**:

- **Server Members**: members joining, leaving and changing.
- **Message Content**: the text of messages that do not mention the bot.
- **Presence**: who is online and what they play.

Slash commands, buttons and forms need none of them. If your code asks
for one that is off, the bot stops at start-up and names it. Reading the text
of messages needs one more line in your code: see [Intents](intents.md).

RDA is for bot accounts. Automating a user account with its token (a
"self-bot") breaks Discord's terms and is not supported.

**Next:** [Your first bot](first-bot.md)

# Put it online

The bot stops when you close the terminal. To keep it running, put it on a
computer that is always on: a small Linux server is enough. A bot needs no
domain and no open port.

You need: the bot from [Buttons and forms](buttons-and-forms.md) and a
Linux server you can log in to.

## 1. Build it for release

On the server (or on a computer with the same system):

```sh
cargo build --release
sudo install target/release/suggestion-box /usr/local/bin/
```

A release build ignores `RDA_DEV_GUILD` and registers the commands for
every server the bot is in. Your test server then shows them twice until
you [remove the test copies](command-sync.md).

## 2. Store the token

```sh
sudo install -d -m 700 /etc/suggestion-box
sudo install -m 600 /dev/null /etc/suggestion-box/token
sudo nano /etc/suggestion-box/token
```

Paste the token, save and close. Only root can read the file.

## 3. Run it as a service

Create `/etc/systemd/system/suggestion-box.service`:

```ini
[Unit]
Description=Suggestion box bot
Wants=network-online.target
After=network-online.target

[Service]
ExecStart=/usr/local/bin/suggestion-box
DynamicUser=yes
StateDirectory=suggestion-box
WorkingDirectory=/var/lib/suggestion-box
LoadCredential=token:/etc/suggestion-box/token
Environment=RDA_TOKEN_FILE=%d/token
Restart=on-failure
RestartSec=5
RestartPreventExitStatus=78

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl enable --now suggestion-box
```

`StateDirectory` creates `/var/lib/suggestion-box`, the one folder the bot
may write to, and the bot runs in it. A bot with a [store on
disk](settings.md), such as `Store::local("data/bot.redb")`, keeps its file
there, also through updates.

It now starts with the server and comes back after a crash. Exit code 78
means that the setup is wrong, for example a rejected token; restarting
does not help then, so systemd leaves the bot stopped. `%d` needs systemd
250 or newer.

## 4. Read the log

```sh
journalctl -u suggestion-box -f
```

When a user reports "Something went wrong (ref `1a2b3c`)", search the log
for that reference to find the full error.

<details>
<summary>With Docker instead</summary>

[`deploy/docker/bot.Dockerfile`](../../deploy/docker/bot.Dockerfile) builds
a small image of any RDA bot. Copy it into your project as `Dockerfile`;
[Containers and Kubernetes](containers.md) shows how to run it.

</details>

Run the bot in one place only. Two copies with the same token both answer
every command, so stop the one on your computer first. (If you forget, the
log warns that someone else had already answered an interaction.)

**Next:** [Where to go next](next-steps.md)

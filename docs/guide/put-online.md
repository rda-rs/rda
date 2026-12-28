# Put it online

The bot stops when you close the terminal. To keep it running, put it on a
computer that is always on: a small Linux server (a "VPS" from any hosting
company) is enough. A bot needs no domain and no open port.

You need: the bot from [Buttons and forms](buttons-and-forms.md) and a
Linux server you can log in to. The names below assume that your project is
called `suggestion-box`.

## 1. Copy the bot to the server

A program built on Windows or macOS does not run on Linux, so the server
builds it. In the project folder on your computer:

```sh
ssh you@your-server "mkdir -p suggestion-box"
scp -r Cargo.toml Cargo.lock src you@your-server:suggestion-box/
```

Copy everything else the build reads too, if your project has it: `build.rs`,
`migrations`, `locales`. Leave out `target` and `.env`.

Then log in with `ssh you@your-server` and install Rust and a C compiler,
here on Debian or Ubuntu:

```sh
sudo apt install build-essential curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
```

## 2. Build it for release

On the server:

```sh
cd suggestion-box
cargo build --release
sudo install target/release/suggestion-box /usr/local/bin/
```

A release build ignores `RDA_DEV_GUILD` and registers the commands for
every server the bot is in. Your test server then shows them twice. That is
harmless, and you can [remove the test copies](command-sync.md#remove-the-copies-in-a-test-server).

## 3. Store the token

```sh
sudo install -d -m 700 /etc/suggestion-box
sudo install -m 600 /dev/null /etc/suggestion-box/token
sudo nano /etc/suggestion-box/token
```

Paste the token, save and close. Only root can read the file.

## 4. Run it as a service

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

### Another secret

A database URL or a `VIEW_SECRET` goes the same way as the token: a file in
`/etc/suggestion-box`, and two more lines in the service:

```ini
LoadCredential=database-url:/etc/suggestion-box/database-url
Environment=DATABASE_URL_FILE=%d/database-url
```

`Secret::from_env("DATABASE_URL")` reads the file that `DATABASE_URL_FILE`
names. Afterwards run `sudo systemctl daemon-reload` and restart the service.

## 5. Read the log

```sh
journalctl -u suggestion-box -f
```

When a user reports "Something went wrong (ref `1a2b3c`)", search the log
for that reference to find the full error. [Logs](logs.md) says how to show
more or less.

## Update it

Copy the same files to the server again. Then, on the server, in `suggestion-box`:

```sh
cargo build --release
sudo install target/release/suggestion-box /usr/local/bin/
sudo systemctl restart suggestion-box
```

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

# Keep transcripts and other files

A conversation from a closed ticket, a recording, an export: such data is too
large for the key-value part of a [store](stores.md). Give the store a
directory for it, and save each piece under a name:

```rust
let store = Store::in_memory().blobs_in("data/blobs")?;
let client = Client::from_env()?.store(store).build()?;
```

`blobs_in` works with every store (`Store::local`, `Store::redis`,
`Store::postgres`): the settings and jobs stay there, and the files go into
the directory. A store in memory works without it, which is enough for tests;
its files are gone when the bot stops. In a [container](containers.md), put
the directory on a volume.

In a handler, `ctx.blobs()` gives the storage. A saved piece of data is called
a **blob**.

## Keep the transcripts of tickets

When a ticket is closed, save the conversation under the server's and the
thread's ID:

```rust
/// Saves the conversation of a ticket.
async fn save_ticket(ctx: &impl Context, guild: GuildId, thread: ChannelId) -> Result {
    let transcript = rda::ext::transcript(ctx, thread).limit(2000).await?;
    let name = format!("transcripts/{guild}/{thread}.html");
    ctx.blobs()?.put(&name, transcript.to_html()).await?;
    Ok(())
}
```

Call it in the "Close" button of the [ticket recipe](recipe-tickets.md). Staff
get the file back with a command:

```rust
/// Sends the saved conversation of a closed ticket
#[command(guild_only, default_permissions = MANAGE_THREADS)]
async fn ticket_log(ctx: Ctx, ticket: String) -> Result {
    // Parsing the ID also makes sure that nobody asks for another file.
    let ticket = ticket
        .parse::<ChannelId>()
        .or_user("That is not a ticket ID.")?;
    let name = format!("transcripts/{}/{ticket}.html", ctx.guild_id()?);
    let saved = ctx.blobs()?.get(&name).await?;
    let html = saved.or_user("There is no saved conversation of this ticket.")?;
    ctx.reply("The conversation:")
        .file(Upload::bytes("ticket.html", html))
        .ephemeral()
        .await?;
    Ok(())
}
```

The server's ID comes from the command and not from the member, so staff of
one server cannot read the tickets of another.

## Delete old ones

Conversations are personal data: keep them only as long as you need them. A
[task](tasks.md) deletes what is older than 30 days:

(`tracing::..` writes to the log and needs `cargo add tracing`.)

```rust
#[task(every = hours(24))]
async fn delete_old_transcripts(ctx: TaskCtx) -> Result {
    let deleted = ctx
        .blobs()?
        .delete_older_than("transcripts/", days(30))
        .await?;
    tracing::info!(deleted, "deleted old transcripts");
    Ok(())
}
```

When the bot leaves a server, `blobs.delete_all(&format!("transcripts/{guild}/"))`
deletes everything of it. Keep the `/` at the end: a prefix is plain text, and
without it the ID `12` would also match `123`.

## Look through them

`list` finds blobs by the start of their names, sorted by name, with size and
time:

```rust
# async fn run(ctx: Ctx, guild: GuildId) -> Result {
let mut list = ctx.blobs()?.list(format!("transcripts/{guild}/"));
let (mut count, mut bytes) = (0, 0);
while let Some(blob) = list.next().await? {
    count += 1;
    bytes += blob.size;
}
ctx.reply(format!("{count} conversations, {bytes} bytes")).await?;
# Ok(())
# }
```

## Large files

`put` and `get` hold the whole blob in memory. Write and read larger ones
piece by piece, and memory use stays small, whatever their size:

```rust
# struct Row;
# impl Row { fn to_csv(&self) -> String { String::new() } }
# async fn next_row() -> Result<Option<Row>> { Ok(None) }
# async fn run(blobs: rda::store::Blobs) -> Result {
let mut writer = blobs.create("exports/members.csv").await?;
while let Some(row) = next_row().await? {
    writer.write(row.to_csv().into_bytes()).await?;
}
writer.finish().await?;

if let Some(mut reader) = blobs.open("exports/members.csv").await? {
    while let Some(piece) = reader.read().await? {
        // Send `piece` on, for example to a website.
    }
}
# Ok(())
# }
```

The blob appears under its name when `finish` succeeds, all at once. If the
bot crashes before that, or the code returns early with an error, the name
keeps what it had, and the unfinished file is cleaned up.

## Names

- Use `/` for folders, and IDs rather than names that members chose.
- Each part between two `/` has at most 80 bytes, the whole name 512. `..`,
  a `/` at the start or end, and backslashes are refused, so a name can never
  lead out of the directory.
- `A.txt` and `a.txt` are two blobs, on Windows too. To make that possible, a
  capital letter or a space looks different in the file's name on disk
  (`%41.txt`). Names in small letters look the same.

## Several processes

Processes on one machine can share the directory. On several machines it has to
be on a disk that all of them see, or the files go into an S3 bucket: at Amazon,
or at a service with the same protocol, such as Cloudflare R2 or a MinIO server
of your own. Add the crate that has it, in the version of `rda`:

```sh
cargo add rda-store --features blob-s3
```

```rust,ignore
// Reads AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and AWS_REGION, and
// AWS_ENDPOINT_URL for a service that is not Amazon.
let files = rda_store::S3Blobs::from_env("my-bucket")?.prefix("bot/").build()?;
let store = store.with_blobs(files);
```

Keep the bucket private, and give the key the rights to read, write, delete and
list in it, nothing else. Set a rule in the bucket that ends incomplete uploads
after a day: a bot that stops in the middle of a large file leaves its parts
there.

For another storage, implement `rda::store::BlobStore` and pass it to
`Store::with_blobs`.

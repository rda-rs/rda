//! [`transcript`]: a channel's messages as a text or HTML file.

use std::fmt::Write as _;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_model::component::{
    ActionRowChild, ActionRowComponent, ButtonComponent, CollapsibleChild, CollapsibleComponent,
    ContainerChild, ContainerComponent, MessageComponent, SectionAccessory, SectionComponent,
};
use rda_model::id::ChannelId;
use rda_model::message::{Attachment, Message, MessageEmbed, MessageStickerItem, Poll};
use rda_model::user::User;

use super::AsHttp;
use crate::error::Result;

/// How many messages a [`transcript`] holds unless
/// [`limit`](FetchTranscript::limit) sets another number.
const DEFAULT_LIMIT: usize = 1000;

/// Reads the newest messages of a channel or thread, to save them as a file:
/// a closed ticket, or a channel about to be deleted. Set how many with
/// [`limit`](FetchTranscript::limit), then await it.
///
/// The bot needs the View Channel and Read Message History permissions.
/// Without the privileged `MESSAGE_CONTENT` intent, Discord leaves out the
/// text of other users' messages, except those that mention the bot.
///
/// # Errors
///
/// When awaited: an error when Discord refuses to list the messages.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, log: rda::model::id::ChannelId) -> rda::Result {
/// use rda::prelude::*;
///
/// let transcript = rda::ext::transcript(&ctx, ctx.channel_id()).limit(500).await?;
/// let file = transcript.html_file("ticket.html");
/// log.send(&ctx, Reply::new().content("Ticket closed").file(file)).await?;
/// # Ok(()) }
/// ```
pub fn transcript(via: &impl AsHttp, channel: impl Into<ChannelId>) -> FetchTranscript {
    FetchTranscript {
        http: via.as_http().clone(),
        channel: channel.into(),
        limit: DEFAULT_LIMIT,
    }
}

/// Fetches a [`Transcript`]; made by [`transcript`].
#[derive(Debug)]
#[must_use = "nothing is fetched until it is awaited"]
pub struct FetchTranscript {
    http: Http,
    channel: ChannelId,
    limit: usize,
}

impl FetchTranscript {
    /// Reads at most the newest `messages`, by default 1000. Discord returns
    /// 100 per request, so a long transcript takes some seconds.
    pub fn limit(mut self, messages: usize) -> Self {
        self.limit = messages;
        self
    }
}

impl IntoFuture for FetchTranscript {
    type Output = Result<Transcript>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut messages = self
                .http
                .channel_messages(self.channel)
                .limit(self.limit)
                .collect()
                .await?;
            messages.reverse();
            Ok(Transcript { messages })
        })
    }
}

/// A channel's messages, oldest first, read with [`transcript`].
///
/// Files are listed with their links, not stored: Discord's links to files
/// stop working after about a day, and once the message is deleted.
// discord: developers/reference.mdx, "Signed Attachment CDN URLs".
#[derive(Clone, Debug)]
pub struct Transcript {
    messages: Vec<Message>,
}

impl Transcript {
    /// A transcript of `messages`, which should be oldest first.
    pub fn new(messages: Vec<Message>) -> Self {
        Self { messages }
    }

    /// The messages, oldest first.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The transcript as plain text. Each message starts a line with its time
    /// and author; the rest of its text, its files, embeds, components and
    /// polls, and what it forwards, follow on indented lines, those after
    /// the text with a `*`: a second line of the text that reads like a file
    /// or an embed cannot be taken for one.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for message in &self.messages {
            // Writing to a `String` cannot fail.
            let _ = writeln!(
                out,
                "[{}] {} ({}): {}",
                message.timestamp,
                message.author.display_name(),
                message.author.username,
                indented(&readable(message), "    ")
            );
            for Extra { kind, text, link } in extras(message) {
                let text = indented(&text, "        ");
                let line = format!("  * {kind}: {text} {link}");
                let _ = writeln!(out, "{}", line.trim_end());
            }
        }
        out
    }

    /// The transcript as an HTML page that needs no other files. All text
    /// from messages is escaped, and the page runs no scripts.
    pub fn to_html(&self) -> String {
        let mut out = String::from(HEAD);
        for message in &self.messages {
            let _ = write!(
                out,
                "<article><b>{}</b> <small>{} · {}</small><p>{}</p>",
                escape(message.author.display_name()),
                escape(&message.author.username),
                message.timestamp,
                escape(&readable(message))
            );
            for Extra { kind, text, link } in extras(message) {
                let text = escape(&text);
                // Only web links become links.
                if link.starts_with("https://") {
                    let _ = write!(
                        out,
                        "<p>{kind}: <a href=\"{}\" rel=\"noreferrer\">{text}</a></p>",
                        escape(&link)
                    );
                } else {
                    let _ = write!(out, "<p>{kind}: {text}</p>");
                }
            }
            out.push_str("</article>\n");
        }
        out.push_str("</main></html>\n");
        out
    }

    /// [`to_text`](Self::to_text) as a file called `name`, to attach to a
    /// message.
    pub fn text_file(&self, name: impl AsRef<str>) -> Upload {
        Upload::bytes(name, self.to_text().into_bytes())
    }

    /// [`to_html`](Self::to_html) as a file called `name`, to attach to a
    /// message.
    pub fn html_file(&self, name: impl AsRef<str>) -> Upload {
        Upload::bytes(name, self.to_html().into_bytes())
    }
}

/// The start of the HTML page. The policy forbids scripts and every request.
const HEAD: &str = "<!doctype html><html><meta charset=\"utf-8\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\">\
<title>Transcript</title><style>\
body{font:16px/1.4 sans-serif;max-width:50rem;margin:2rem auto;padding:0 1rem;background:#fff;color:#222}\
article{border-top:1px solid #ddd;padding:.6rem 0}p{margin:.3rem 0;white-space:pre-wrap;overflow-wrap:anywhere}\
small{color:#666}</style><main>\n";

/// The message's text, with the users it mentions by name; for a system
/// message, what it says.
fn readable(message: &Message) -> String {
    message
        .system_text()
        .unwrap_or_else(|| with_names(&message.content, &message.mentions))
}

/// `text` with the mentions of `users` as their names.
fn with_names(text: &str, users: &[User]) -> String {
    let mut text = text.to_owned();
    for user in users {
        let name = format!("@{}", user.display_name());
        text = text
            .replace(&user.id.mention().to_string(), &name)
            // The older form of a mention.
            .replace(&format!("<@!{}>", user.id), &name);
    }
    text
}

/// Something a message has besides its text.
struct Extra {
    kind: &'static str,
    /// May have several lines.
    text: String,
    /// May be empty.
    link: String,
}

/// What a message has besides its text, in the order Discord shows it.
fn extras(message: &Message) -> Vec<Extra> {
    let mut out = Extras {
        mentions: &message.mentions,
        found: Vec::new(),
    };
    // Not `Message::parts`, which has no mentions.
    for snapshot in message.message_snapshots.iter().flatten() {
        let forwarded = &snapshot.message;
        out.mentions = &forwarded.mentions;
        out.add("Forwarded", &forwarded.content, "");
        out.files(&forwarded.attachments, forwarded.sticker_items.as_deref());
        out.embeds(&forwarded.embeds);
        out.components(&forwarded.components);
    }
    out.mentions = &message.mentions;
    out.files(&message.attachments, message.sticker_items.as_deref());
    out.embeds(&message.embeds);
    out.components(&message.components);
    if let Some(poll) = &message.poll {
        out.poll(poll);
    }
    out.found
}

struct Extras<'a> {
    mentions: &'a [User],
    found: Vec<Extra>,
}

/// Adds the content of the components of one of the enums that hold them:
/// they differ in what they allow, not in the names.
macro_rules! children {
    ($out:ident, $kind:ident, $components:expr, $($more:ident),*) => {
        for component in $components {
            match component {
                $kind::ActionRow(row) => $out.row(row),
                $kind::File(file) => $out.add(
                    "File",
                    file.name.as_deref().unwrap_or("file"),
                    &file.file.url,
                ),
                $kind::MediaGallery(gallery) => {
                    for item in &gallery.items {
                        $out.media(item.description.as_deref(), &item.media.url);
                    }
                }
                $kind::Section(section) => $out.section(section),
                $kind::TextDisplay(text) => $out.add("Text", &text.content, ""),
                $($kind::$more(inner) => $out.nested(inner),)*
                _ => {}
            }
        }
    };
}

/// A component that holds others.
trait Nested {
    fn add_to(&self, out: &mut Extras<'_>);
}

impl Nested for ContainerComponent {
    fn add_to(&self, out: &mut Extras<'_>) {
        children!(out, ContainerChild, &self.components, Collapsible);
    }
}

impl Nested for CollapsibleComponent {
    fn add_to(&self, out: &mut Extras<'_>) {
        for item in &self.items {
            let label = match &item.description {
                Some(description) => format!("{}\n{description}", item.label),
                None => item.label.to_string(),
            };
            out.add("Text", &label, "");
            children!(out, CollapsibleChild, &item.components,);
        }
    }
}

impl Extras<'_> {
    /// Adds an extra, unless it says nothing.
    fn add(&mut self, kind: &'static str, text: &str, link: &str) {
        if !text.is_empty() || !link.is_empty() {
            self.found.push(Extra {
                kind,
                text: with_names(text, self.mentions),
                link: link.to_owned(),
            });
        }
    }

    fn media(&mut self, description: Option<&str>, link: &str) {
        self.add("Media", description.unwrap_or("image or video"), link);
    }

    fn files(&mut self, files: &[Attachment], stickers: Option<&[MessageStickerItem]>) {
        for file in files {
            self.add("File", &file.filename, &file.url);
        }
        for sticker in stickers.into_iter().flatten() {
            self.add("Sticker", &sticker.name, "");
        }
    }

    fn embeds(&mut self, embeds: &[MessageEmbed]) {
        for embed in embeds {
            let mut lines: Vec<String> = Vec::new();
            lines.extend(embed.title.as_deref().map(str::to_owned));
            lines.extend(embed.author.as_ref().map(|author| author.name.to_string()));
            lines.extend(embed.description.as_deref().map(str::to_owned));
            for field in embed.fields.iter().flatten() {
                lines.push(format!("{}: {}", field.name, field.value));
            }
            lines.extend(embed.footer.as_ref().map(|footer| footer.text.to_string()));
            self.add(
                "Embed",
                &lines.join("\n"),
                embed.url.as_deref().unwrap_or_default(),
            );
            for image in [&embed.image, &embed.thumbnail].into_iter().flatten() {
                if let Some(link) = &image.url {
                    self.media(image.description.as_deref(), link);
                }
            }
            for container in embed.components.iter().flatten() {
                container.add_to(self);
            }
        }
    }

    fn components(&mut self, components: &[MessageComponent]) {
        let out = self;
        children!(out, MessageComponent, components, Container, Collapsible);
    }

    fn nested(&mut self, component: &impl Nested) {
        component.add_to(self);
    }

    fn row(&mut self, row: &ActionRowComponent) {
        for component in &row.components {
            if let ActionRowChild::Button(button) = component {
                self.button(button);
            }
        }
    }

    fn button(&mut self, button: &ButtonComponent) {
        let emoji = button.emoji.as_ref().map(|emoji| &*emoji.name);
        let label = button.label.as_deref().or(emoji).unwrap_or_default();
        self.add("Button", label, button.url.as_deref().unwrap_or_default());
    }

    fn section(&mut self, section: &SectionComponent) {
        for text in &section.components {
            self.add("Text", &text.content, "");
        }
        match &section.accessory {
            SectionAccessory::Button(button) => self.button(button),
            SectionAccessory::Thumbnail(image) => {
                self.media(image.description.as_deref(), &image.media.url);
            }
            _ => {}
        }
    }

    fn poll(&mut self, poll: &Poll) {
        let mut text = poll.question.text.as_deref().unwrap_or_default().to_owned();
        for answer in &poll.answers {
            let name = answer.poll_media.text.as_deref().unwrap_or_default();
            let _ = write!(text, "\n- {name}");
            if let Some(results) = &poll.results {
                // Answers nobody chose are left out.
                let votes = results
                    .answer_counts
                    .iter()
                    .find(|entry| entry.id == answer.answer_id)
                    .map_or(0, |entry| entry.count);
                let _ = write!(text, " ({votes})");
            }
        }
        self.add("Poll", &text, "");
    }
}

/// `text` with every line after the first moved in by `indent`, so nobody
/// can write what looks like another message.
fn indented(text: &str, indent: &str) -> String {
    text.lines()
        .collect::<Vec<_>>()
        .join(&format!("\n{indent}"))
}

/// `text` for HTML, in an element or a quoted attribute.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(character),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson as _;

    use super::*;

    fn message(content: &str, rest: &str) -> Message {
        let content = serde_json::to_string(content).unwrap();
        let json = format!(
            r#"{{"id": "1", "channel_id": "2", "author": {{"id": "7", "username": "sam",
            "global_name": "Sam <b>", "discriminator": "0"}}, "content": {content},
            "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
            "mention_everyone": false, "mentions": [{{"id": "8", "username": "kim",
            "discriminator": "0"}}], "mention_roles": [], "pinned": false, "type": 0 {rest}}}"#
        );
        Message::from_json(&mut json.into_bytes()).unwrap()
    }

    const FILE: &str = r#", "embeds": [{"title": "T\"x", "url": "javascript:alert(1)"}],
        "attachments": [{"id": "3", "filename": "a<b>.png", "size": 1,
        "url": "https://cdn.discordapp.com/a?x=1&y=2", "proxy_url": "https://x"}]"#;

    #[test]
    fn html_escapes_everything_users_write() {
        let page = Transcript::new(vec![message("<script>x</script> <@8>", FILE)]).to_html();
        assert!(
            page.contains("&lt;script&gt;x&lt;/script&gt; @kim"),
            "{page}"
        );
        assert!(page.contains("Sam &lt;b&gt;"), "{page}");
        assert!(
            page.contains(r#"<a href="https://cdn.discordapp.com/a?x=1&amp;y=2" rel="noreferrer">a&lt;b&gt;.png</a>"#),
            "{page}"
        );
        assert!(page.contains("Embed: T&quot;x"), "{page}");
        assert!(
            !page.contains("javascript:") && !page.contains("<script"),
            "{page}"
        );
    }

    #[test]
    fn system_messages_say_what_happened() {
        let mut joined = message("", r#", "embeds": [], "attachments": []"#);
        joined.kind = rda_model::message::MessageType::UserJoin;
        let text = Transcript::new(vec![joined]).to_text();
        assert!(
            text.ends_with("(sam): Sam <b> joined the server.\n"),
            "{text}"
        );
    }

    #[test]
    fn everything_readable_is_kept() {
        let rest = r#", "attachments": [], "flags": 32768,
            "embeds": [{"title": "Rules", "description": "Be nice",
                "author": {"name": "Staff"}, "footer": {"text": "v2"},
                "fields": [{"name": "First", "value": "No spam", "inline": false}],
                "image": {"url": "https://x/i.png"}}],
            "components": [{"type": 17, "id": 1, "accent_color": null, "spoiler": false,
                "components": [{"type": 10, "id": 2, "content": "Hello <@8>"},
                    {"type": 1, "id": 3, "components": [{"type": 2, "id": 4, "style": 5,
                        "label": "Site", "url": "https://x/site"}]}]}],
            "poll": {"allow_multiselect": false, "layout_type": 1, "expiry": null,
                "question": {"text": "Lunch?"},
                "answers": [{"answer_id": 1, "poll_media": {"text": "Soup"}},
                    {"answer_id": 2, "poll_media": {"text": "Bread"}}],
                "results": {"is_finalized": false,
                    "answer_counts": [{"id": 2, "count": 3, "me_voted": false}]}},
            "message_snapshots": [{"message": {"type": 0, "content": "from elsewhere",
                "attachments": [], "components": [], "embeds": [], "flags": 0, "mentions": [],
                "mention_roles": [], "timestamp": "2026-01-01T00:00:00Z",
                "edited_timestamp": null}}]"#;
        let text = Transcript::new(vec![message("a\nb", rest)]).to_text();
        let (_, content) = text.split_once("(sam): ").unwrap();
        let expected = [
            "a",
            "    b",
            "  * Forwarded: from elsewhere",
            "  * Embed: Rules",
            "        Staff",
            "        Be nice",
            "        First: No spam",
            "        v2",
            "  * Media: image or video https://x/i.png",
            "  * Text: Hello @kim",
            "  * Button: Site https://x/site",
            "  * Poll: Lunch?",
            "        - Soup (0)",
            "        - Bread (3)",
        ];
        assert_eq!(content.lines().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn text_has_one_line_per_message() {
        let text = Transcript::new(vec![
            message("hi <@!8>", r#", "embeds": [], "attachments": []"#),
            message("", FILE),
        ])
        .to_text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].ends_with("Sam <b> (sam): hi @kim"), "{text}");
        assert!(
            lines[2].starts_with("  * File: a<b>.png https://"),
            "{text}"
        );
    }
}

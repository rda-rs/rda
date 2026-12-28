//! [`Embed`]: the rich box with a title, description, fields and images
//! that a message can carry, and the limits Discord puts on it.
//!
//! An [`Embed`] is built with one call per part and converts into the
//! request type [`RichEmbed`] that [`Reply::embed`](super::Reply::embed)
//! and the other message builders take. Footers, authors and fields have
//! their own small types ([`EmbedFooter`], [`EmbedAuthor`],
//! [`EmbedField`]) for the parts that are more than one text; the
//! common case takes plain text:
//!
//! ```
//! use rda_http::builders::{Embed, Reply};
//! use rda_http::builders::embed::EmbedFooter;
//! use rda_model::color::Color;
//!
//! let embed = Embed::new()
//!     .title("Server info")
//!     .description("A friendly place to talk about Rust.")
//!     .field("Members", "42")
//!     .inline_field("Online", "7")
//!     .inline_field("Boosts", "3")
//!     .footer(EmbedFooter::new("Requested by Ferris").icon("https://example.com/ferris.png"))
//!     .author("Server bot")
//!     .color(Color::BLURPLE);
//! embed.validate().unwrap();
//! let reply = Reply::from(embed);
//! # let _ = reply;
//! ```
//!
//! # Limits
//!
//! Discord rejects an embed with a title over [`MAX_TITLE_CHARS`]
//! characters, a description over [`MAX_DESCRIPTION_CHARS`], more than
//! [`MAX_FIELDS`] fields, a field name over [`MAX_FIELD_NAME_CHARS`] or
//! value over [`MAX_FIELD_VALUE_CHARS`], a footer over
//! [`MAX_FOOTER_CHARS`] or an author name over [`MAX_AUTHOR_CHARS`]; and
//! a message whose embeds hold more than [`MAX_TOTAL_CHARS`] characters
//! of those texts together. An image's or thumbnail's alt text may hold
//! up to [`MAX_IMAGE_ALT_CHARS`] characters; it does not count towards
//! the total. Discord trims leading and trailing
//! whitespace before counting, and so does RDA. [`Embed::validate`]
//! checks one embed; [`Reply::validate`](super::Reply::validate) checks
//! every embed of a message and their total, and RDA's send paths call
//! it, so a message over a limit fails before it is sent.

use std::fmt;

use rda_model::cdn::CdnUrl;
use rda_model::color::Color;
use rda_model::message::{MessageEmbed, MessageEmbedField, MessageEmbedImage};
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

use super::ValidationError;
use crate::api::{
    RichEmbed, RichEmbedAuthor, RichEmbedField, RichEmbedFooter, RichEmbedImage, RichEmbedThumbnail,
};

// discord: developers/resources/message.mdx, "Embed Limits".
/// The longest embed title, in characters.
pub const MAX_TITLE_CHARS: usize = 256;
/// The longest embed description, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 4096;
/// The most fields in one embed.
pub const MAX_FIELDS: usize = 25;
/// The longest field name, in characters.
pub const MAX_FIELD_NAME_CHARS: usize = 256;
/// The longest field value, in characters.
pub const MAX_FIELD_VALUE_CHARS: usize = 1024;
/// The longest footer text, in characters.
pub const MAX_FOOTER_CHARS: usize = 2048;
/// The longest author name, in characters.
pub const MAX_AUTHOR_CHARS: usize = 256;
// discord: discord-api-spec openapi.json, `RichEmbedImage` and
// `RichEmbedThumbnail`: `description` has `maxLength: 4096`; message.mdx,
// "Embed Image Structure": `description` is the image's alt text.
/// The longest alt text (description) of an embed image or thumbnail, in
/// characters.
pub const MAX_IMAGE_ALT_CHARS: usize = 4096;
/// The most characters of titles, descriptions, field names and values,
/// footer texts and author names across all embeds of one message.
pub const MAX_TOTAL_CHARS: usize = 6000;

/// An embed to send, built part by part.
///
/// Every setter replaces what an earlier call of it set, except the field
/// methods, which add fields in order. Nothing is checked while building;
/// call [`validate`](Self::validate), or let the send path check the
/// message (see the [module docs](self#limits)).
///
/// An `Embed` converts into a [`RichEmbed`] (`From`), the request type
/// the message builders take, and into a [`Reply`](super::Reply) that
/// holds only this embed, so `ctx.reply(embed)` and `channel.send(..)`
/// take it directly. Parts this builder has no method for (an embed's
/// provider or video, an image's size) are set on the [`RichEmbed`]
/// after converting.
///
/// It is written and read with serde in the shape Discord uses for embeds,
/// so it can stand in a configuration file, a column of a database or the
/// stored data of a bot as it is, next to what embed editors on the web
/// make. Reading takes what the conversion from a received
/// [`MessageEmbed`] takes and ignores other keys. It needs a format that
/// describes itself, such as JSON, TOML, YAML or MessagePack with named
/// fields.
///
/// # Examples
///
/// ```
/// use rda_http::api::RichEmbed;
/// use rda_http::builders::Embed;
/// use rda_model::color::Color;
/// use rda_model::timestamp::Timestamp;
///
/// let embed = Embed::new()
///     .title("Release 1.2")
///     .url("https://example.com/releases/1.2")
///     .description("Select menus name their kind now.")
///     .inline_field("Downloads", "1024")
///     .inline_field("Stars", "512")
///     .thumbnail("https://example.com/logo.png")
///     .color(Color::GREEN)
///     .timestamp(Timestamp::from_unix_millis(1_700_000_000_000).unwrap());
/// let json = serde_json::to_value(RichEmbed::from(embed)).unwrap();
/// assert_eq!(json["fields"][0]["inline"], true);
/// assert_eq!(json["color"], 0x57F287);
/// ```
///
/// An embed from a file:
///
/// ```
/// use rda_http::builders::Embed;
///
/// let text = r#"{"title": "Welcome!", "description": "Say hello.", "color": 5763719}"#;
/// let embed: Embed = serde_json::from_str(text)?;
/// assert_eq!(serde_json::from_str::<Embed>(&serde_json::to_string(&embed)?)?, embed);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct Embed {
    title: Option<Str>,
    description: Option<Str>,
    url: Option<Str>,
    color: Option<Color>,
    timestamp: Option<Timestamp>,
    fields: Vec<EmbedField>,
    footer: Option<EmbedFooter>,
    author: Option<EmbedAuthor>,
    image: Option<EmbedImage>,
    thumbnail: Option<EmbedImage>,
}

impl Embed {
    /// An empty embed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the title, the bold line at the top, up to
    /// [`MAX_TITLE_CHARS`] characters. With [`url`](Self::url) it becomes
    /// a link.
    pub fn title(mut self, title: impl Into<Str>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the description, the main text under the title, up to
    /// [`MAX_DESCRIPTION_CHARS`] characters. It may use markdown,
    /// including masked links (`[text](https://...)`).
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets the address the title links to. Discord takes only `http` and
    /// `https` addresses here. A message with several embeds that have the
    /// same URL shows only the first of them.
    // discord: developers/resources/message.mdx, "Embed Limits": embeds
    // are deduplicated by URL.
    pub fn url(mut self, url: impl Into<Str>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Sets the color of the stripe on the embed's left edge: a
    /// [`Color`] constant, [`Color::from_rgb`], or a `0xRRGGBB` integer.
    pub fn color(mut self, color: impl Into<Color>) -> Self {
        self.color = Some(color.into());
        self
    }

    /// Sets the time shown next to the footer; Discord shows it in each
    /// viewer's own time zone. The builder never reads the clock: pass the
    /// time to show, such as when the event happened.
    pub fn timestamp(mut self, timestamp: Timestamp) -> Self {
        self.timestamp = Some(timestamp);
        self
    }

    /// Adds a field shown on its own line: `name` in bold above `value`.
    /// Names hold up to [`MAX_FIELD_NAME_CHARS`] characters, values up to
    /// [`MAX_FIELD_VALUE_CHARS`], and an embed up to [`MAX_FIELDS`]
    /// fields.
    pub fn field(self, name: impl Into<Str>, value: impl Into<Str>) -> Self {
        self.add_field(EmbedField::new(name, value))
    }

    /// Adds a field that Discord may show next to the inline fields
    /// before and after it, up to three in a row on desktop (fewer when
    /// the embed has a thumbnail); otherwise like [`field`](Self::field).
    pub fn inline_field(self, name: impl Into<Str>, value: impl Into<Str>) -> Self {
        self.add_field(EmbedField::new(name, value).inline())
    }

    /// Adds a field built with [`EmbedField`], for fields whose
    /// inlineness is decided at runtime.
    pub fn add_field(mut self, field: EmbedField) -> Self {
        self.fields.push(field);
        self
    }

    /// Adds every field of `fields`, in order.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Embed;
    /// use rda_http::builders::embed::EmbedField;
    ///
    /// let scores = [("Anna", 12), ("Ben", 9)];
    /// let embed = Embed::new().title("Scores").fields(
    ///     scores
    ///         .iter()
    ///         .map(|(name, points)| EmbedField::new(*name, points.to_string()).inline()),
    /// );
    /// assert_eq!(embed.field_count(), 2);
    /// ```
    pub fn fields(mut self, fields: impl IntoIterator<Item = EmbedField>) -> Self {
        self.fields.extend(fields);
        self
    }

    /// Puts a field in front of the one at `index` (0 is the first), or at
    /// the end when there are not that many.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Embed;
    /// use rda_http::builders::embed::EmbedField;
    ///
    /// let embed = Embed::new()
    ///     .field("Status", "Open")
    ///     .insert_field(0, EmbedField::new("Reporter", "Nelly"));
    /// assert_eq!(embed.field_index("Status"), Some(1));
    /// ```
    pub fn insert_field(mut self, index: usize, field: EmbedField) -> Self {
        self.fields.insert(index.min(self.fields.len()), field);
        self
    }

    /// Replaces the field at `index` (0 is the first). Without such a
    /// field, nothing changes; [`field_index`](Self::field_index) finds one
    /// by its name.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Embed;
    /// use rda_http::builders::embed::EmbedField;
    /// use rda_model::message::Message;
    ///
    /// /// The embed of a report the bot sent, marked as done.
    /// fn close(report: &Message) -> Option<Embed> {
    ///     let embed = Embed::from(report.embeds.first()?);
    ///     let status = embed.field_index("Status")?;
    ///     Some(embed.replace_field(status, EmbedField::new("Status", "Closed")))
    /// }
    /// ```
    pub fn replace_field(mut self, index: usize, field: EmbedField) -> Self {
        if let Some(place) = self.fields.get_mut(index) {
            *place = field;
        }
        self
    }

    /// Removes the field at `index` (0 is the first); the ones after it move
    /// up. Without such a field, nothing changes.
    pub fn remove_field(mut self, index: usize) -> Self {
        if index < self.fields.len() {
            drop(self.fields.remove(index));
        }
        self
    }

    /// Removes every field.
    pub fn clear_fields(mut self) -> Self {
        self.fields.clear();
        self
    }

    /// Where the first field with exactly this name is, to
    /// [replace](Self::replace_field) or [remove](Self::remove_field) it.
    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| &*field.name == name)
    }

    /// How many fields the embed has.
    pub fn field_count(&self) -> usize {
        self.fields.len()
    }

    /// Sets the footer, the small line at the bottom: plain text (up to
    /// [`MAX_FOOTER_CHARS`] characters), or an [`EmbedFooter`] with an
    /// icon.
    pub fn footer(mut self, footer: impl Into<EmbedFooter>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    /// Sets the author, the small line above the title: a plain name (up
    /// to [`MAX_AUTHOR_CHARS`] characters), or an [`EmbedAuthor`] with an
    /// icon and a link.
    pub fn author(mut self, author: impl Into<EmbedAuthor>) -> Self {
        self.author = Some(author.into());
        self
    }

    /// Sets the large image under the fields: a plain URL, or an
    /// [`EmbedImage`] with alt text. The URL is an `http` or `https`
    /// address, or `attachment://<name>` for a file sent with the message
    /// (see [`Upload::name`](super::upload::Upload::name)).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Embed;
    /// use rda_http::builders::embed::EmbedImage;
    ///
    /// let plain = Embed::new().image("https://example.com/chart.png");
    /// let described = Embed::new().image(
    ///     EmbedImage::new("attachment://chart.png").description("Members per day, rising from 10 to 42"),
    /// );
    /// # let _ = (plain, described);
    /// ```
    pub fn image(mut self, image: impl Into<EmbedImage>) -> Self {
        self.image = Some(image.into());
        self
    }

    /// Sets the small image in the top right corner: a plain URL or an
    /// [`EmbedImage`] with alt text, as for [`image`](Self::image).
    pub fn thumbnail(mut self, thumbnail: impl Into<EmbedImage>) -> Self {
        self.thumbnail = Some(thumbnail.into());
        self
    }

    /// The characters of the embed that count towards a message's
    /// [`MAX_TOTAL_CHARS`]: its title, description, field names and
    /// values, footer text and author name, each without leading and
    /// trailing whitespace.
    pub fn total_chars(&self) -> usize {
        self.texts().total()
    }

    /// Checks the embed against Discord's limits for one embed. A message
    /// also limits all its embeds together; [`Reply::validate`](super::Reply::validate)
    /// checks that as well.
    ///
    /// # Errors
    ///
    /// The first limit broken, as a [`ValidationError`] whose path names
    /// the part, such as `title`, `fields[3].value` or
    /// `image.description`: a text over its limit (see the
    /// [module docs](self#limits)), more than
    /// [`MAX_FIELDS`] fields, or more than [`MAX_TOTAL_CHARS`] characters
    /// in all.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Embed;
    ///
    /// let long = "x".repeat(1025);
    /// let error = Embed::new().field("Log", long).validate().unwrap_err();
    /// assert_eq!(error.path, "fields[0].value");
    /// assert_eq!(error.to_string(), "fields[0].value: characters is 1025, the limit is 1024");
    /// ```
    pub fn validate(&self) -> Result<(), ValidationError> {
        let total = self.texts().check(format_args!(""))?;
        if total > MAX_TOTAL_CHARS {
            return Err(ValidationError::new(
                "embed",
                "total characters",
                MAX_TOTAL_CHARS,
                total,
            ));
        }
        Ok(())
    }

    fn texts(&self) -> Texts<'_> {
        Texts {
            title: self.title.as_deref(),
            description: self.description.as_deref(),
            fields: self
                .fields
                .iter()
                .map(|field| (&*field.name, &*field.value))
                .collect(),
            footer: self.footer.as_ref().map(|footer| &*footer.text),
            author: self.author.as_ref().map(|author| &*author.name),
            image_alt: self.image.as_ref().and_then(|image| image.alt.as_deref()),
            thumbnail_alt: self
                .thumbnail
                .as_ref()
                .and_then(|thumbnail| thumbnail.alt.as_deref()),
        }
    }
}

/// The embed of a received message, to change it and send it again:
///
/// ```no_run
/// # async fn example(http: rda_http::client::Http, message: rda_model::message::Message) -> Result<(), Box<dyn std::error::Error>> {
/// use rda_http::builders::{Embed, Reply};
/// use rda_model::color::Color;
///
/// if let Some(embed) = message.embeds.first() {
///     let done = Embed::from(embed).color(Color::GREEN).footer("Done");
///     let body = Reply::from(done);
///     // ... edit the message with it
/// #   let _ = (body, &http);
/// }
/// # Ok(()) }
/// ```
///
/// Everything this builder can set is taken over. The rest is left out: what
/// only Discord sets for a link preview (its video, its provider) and the
/// sizes of images, which Discord measures again. Reading embeds of other
/// people's messages needs the message content intent.
///
/// Images keep the link they were received with. Links to files on Discord
/// expire, but Discord renews the ones in embeds.
// discord: developers/reference.mdx, "Signed Attachment CDN URLs".
impl From<&MessageEmbed> for Embed {
    fn from(embed: &MessageEmbed) -> Self {
        let image = |image: &Option<MessageEmbedImage>| {
            let image = image.as_ref()?;
            Some(EmbedImage {
                url: image.url.clone()?,
                alt: image.description.clone(),
            })
        };
        Self {
            title: embed.title.clone(),
            description: embed.description.clone(),
            url: embed.url.clone(),
            color: embed.color,
            timestamp: embed.timestamp,
            fields: embed
                .fields
                .iter()
                .flatten()
                .map(EmbedField::from)
                .collect(),
            footer: embed.footer.as_ref().map(|footer| EmbedFooter {
                text: footer.text.clone(),
                icon: footer.icon_url.clone(),
            }),
            author: embed.author.as_ref().map(|author| EmbedAuthor {
                name: author.name.clone(),
                icon: author.icon_url.clone(),
                url: author.url.clone(),
            }),
            image: image(&embed.image),
            thumbnail: image(&embed.thumbnail),
        }
    }
}

/// Like the conversion from a reference.
impl From<MessageEmbed> for Embed {
    fn from(embed: MessageEmbed) -> Self {
        Self::from(&embed)
    }
}

impl serde_core::Serialize for Embed {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        RichEmbed::from(self.clone()).serialize(serializer)
    }
}

impl<'de> serde_core::Deserialize<'de> for Embed {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        MessageEmbed::deserialize(deserializer).map(Self::from)
    }
}

impl From<Embed> for RichEmbed {
    fn from(embed: Embed) -> Self {
        let mut rich = RichEmbed::new();
        if let Some(title) = embed.title {
            rich = rich.title(title);
        }
        if let Some(description) = embed.description {
            rich = rich.description(description);
        }
        if let Some(url) = embed.url {
            rich = rich.url(url);
        }
        if let Some(color) = embed.color {
            rich = rich.color(color);
        }
        if let Some(timestamp) = embed.timestamp {
            rich = rich.timestamp(timestamp);
        }
        if !embed.fields.is_empty() {
            rich = rich.fields(embed.fields.into_iter().map(RichEmbedField::from));
        }
        if let Some(footer) = embed.footer {
            rich = rich.footer(footer.into());
        }
        if let Some(author) = embed.author {
            rich = rich.author(author.into());
        }
        if let Some(image) = embed.image {
            rich = rich.image(image.into());
        }
        if let Some(thumbnail) = embed.thumbnail {
            rich = rich.thumbnail(thumbnail.into());
        }
        rich
    }
}

/// One field of an [`Embed`]: a bold name above a value. Most fields are
/// added with [`Embed::field`] and [`Embed::inline_field`]; build one
/// here to decide its inlineness at runtime or to collect fields first.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct EmbedField {
    name: Str,
    value: Str,
    inline: bool,
}

impl EmbedField {
    /// A field on its own line with this `name` and `value`.
    pub fn new(name: impl Into<Str>, value: impl Into<Str>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            inline: false,
        }
    }

    /// Lets the field sit next to the inline fields around it; see
    /// [`Embed::inline_field`].
    pub fn inline(self) -> Self {
        self.inline_if(true)
    }

    /// Makes the field inline if `condition` is true and puts it on its
    /// own line if it is false.
    pub fn inline_if(mut self, condition: bool) -> Self {
        self.inline = condition;
        self
    }
}

/// A field of a received embed.
impl From<&MessageEmbedField> for EmbedField {
    fn from(field: &MessageEmbedField) -> Self {
        Self::new(field.name.clone(), field.value.clone()).inline_if(field.is_inline())
    }
}

impl From<EmbedField> for RichEmbedField {
    /// The field; a field on its own line leaves `inline` out, which
    /// Discord reads as `false`.
    fn from(field: EmbedField) -> Self {
        let rich = RichEmbedField::new(field.name, field.value);
        if field.inline {
            rich.inline(true)
        } else {
            rich
        }
    }
}

/// The footer of an [`Embed`]: a line of small text with an optional
/// icon. Plain text converts into one, so [`Embed::footer`] takes either.
///
/// # Examples
///
/// ```
/// use rda_http::builders::Embed;
/// use rda_http::builders::embed::EmbedFooter;
///
/// let plain = Embed::new().footer("Page 1 of 3");
/// let with_icon = Embed::new()
///     .footer(EmbedFooter::new("Powered by RDA").icon("https://example.com/icon.png"));
/// # let _ = (plain, with_icon);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct EmbedFooter {
    text: Str,
    icon: Option<Str>,
}

impl EmbedFooter {
    /// A footer with this `text` and no icon.
    pub fn new(text: impl Into<Str>) -> Self {
        Self {
            text: text.into(),
            icon: None,
        }
    }

    /// Sets the small icon before the text: an `http` or `https` address,
    /// or `attachment://<name>` for a file sent with the message.
    pub fn icon(mut self, url: impl Into<Str>) -> Self {
        self.icon = Some(url.into());
        self
    }
}

impl From<&str> for EmbedFooter {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<String> for EmbedFooter {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<Str> for EmbedFooter {
    fn from(text: Str) -> Self {
        Self::new(text)
    }
}

impl From<EmbedFooter> for RichEmbedFooter {
    fn from(footer: EmbedFooter) -> Self {
        let rich = RichEmbedFooter::new().text(footer.text);
        match footer.icon {
            Some(icon) => rich.icon_url(icon),
            None => rich,
        }
    }
}

/// The author of an [`Embed`]: a small name above the title, with an
/// optional icon and link. A plain name converts into one, so
/// [`Embed::author`] takes either.
///
/// # Examples
///
/// ```
/// use rda_http::builders::Embed;
/// use rda_http::builders::embed::EmbedAuthor;
///
/// let embed = Embed::new().author(
///     EmbedAuthor::new("Ferris")
///         .icon("https://example.com/ferris.png")
///         .url("https://example.com/users/ferris"),
/// );
/// # let _ = embed;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct EmbedAuthor {
    name: Str,
    icon: Option<Str>,
    url: Option<Str>,
}

impl EmbedAuthor {
    /// An author with this `name`, no icon and no link.
    pub fn new(name: impl Into<Str>) -> Self {
        Self {
            name: name.into(),
            icon: None,
            url: None,
        }
    }

    /// Sets the small round icon before the name: an `http` or `https`
    /// address, or `attachment://<name>` for a file sent with the message.
    pub fn icon(mut self, url: impl Into<Str>) -> Self {
        self.icon = Some(url.into());
        self
    }

    /// Sets the address the name links to; Discord takes only `http` and
    /// `https` addresses here.
    pub fn url(mut self, url: impl Into<Str>) -> Self {
        self.url = Some(url.into());
        self
    }
}

impl From<&str> for EmbedAuthor {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl From<String> for EmbedAuthor {
    fn from(name: String) -> Self {
        Self::new(name)
    }
}

impl From<Str> for EmbedAuthor {
    fn from(name: Str) -> Self {
        Self::new(name)
    }
}

/// The user as the author: their display name (the global name they chose,
/// else their username) with their avatar (or default avatar) as the icon,
/// and no link.
///
/// # Examples
///
/// ```
/// use rda_http::builders::Embed;
/// use rda_model::user::User;
///
/// fn quote(user: &User, text: &str) -> Embed {
///     Embed::new().author(user).description(text)
/// }
/// ```
impl From<&User> for EmbedAuthor {
    fn from(user: &User) -> Self {
        // discord: developers/resources/user.mdx, "User Structure":
        // `global_name` is the display name, or null to show the username.
        let name = user
            .global_name
            .as_ref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&user.username);
        Self::new(name.clone()).icon(user.display_avatar_url())
    }
}

impl From<EmbedAuthor> for RichEmbedAuthor {
    fn from(author: EmbedAuthor) -> Self {
        let mut rich = RichEmbedAuthor::new().name(author.name);
        if let Some(icon) = author.icon {
            rich = rich.icon_url(icon);
        }
        if let Some(url) = author.url {
            rich = rich.url(url);
        }
        rich
    }
}

/// An image or thumbnail of an [`Embed`]: its URL and an optional alt
/// text. A plain URL converts into one, so [`Embed::image`] and
/// [`Embed::thumbnail`] take either.
///
/// Screen readers read the alt text aloud; without it they announce just
/// "image". Describe what the image shows, not that it is an image.
///
/// # Examples
///
/// ```
/// use rda_http::api::RichEmbed;
/// use rda_http::builders::Embed;
/// use rda_http::builders::embed::EmbedImage;
///
/// let embed = Embed::new()
///     .image(EmbedImage::new("https://example.com/map.png").description("A map of the event area"))
///     .thumbnail("https://example.com/logo.png");
/// let json = serde_json::to_value(RichEmbed::from(embed)).unwrap();
/// assert_eq!(json["image"]["description"], "A map of the event area");
/// assert_eq!(json["thumbnail"]["url"], "https://example.com/logo.png");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct EmbedImage {
    url: Str,
    alt: Option<Str>,
}

impl EmbedImage {
    /// An image at `url` without alt text. The URL is an `http` or
    /// `https` address, or `attachment://<name>` for a file sent with the
    /// message.
    pub fn new(url: impl Into<Str>) -> Self {
        Self {
            url: url.into(),
            alt: None,
        }
    }

    /// Sets the alt text, up to [`MAX_IMAGE_ALT_CHARS`] characters;
    /// [`Embed::validate`] and the send paths check the length.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.alt = Some(description.into());
        self
    }
}

impl From<&str> for EmbedImage {
    fn from(url: &str) -> Self {
        Self::new(url)
    }
}

impl From<String> for EmbedImage {
    fn from(url: String) -> Self {
        Self::new(url)
    }
}

impl From<Str> for EmbedImage {
    fn from(url: Str) -> Self {
        Self::new(url)
    }
}

/// The image at Discord's CDN, such as an avatar:
/// `Embed::new().thumbnail(user.display_avatar_url())`.
impl From<CdnUrl> for EmbedImage {
    fn from(url: CdnUrl) -> Self {
        Self::from(&url)
    }
}

/// The image at Discord's CDN.
impl From<&CdnUrl> for EmbedImage {
    fn from(url: &CdnUrl) -> Self {
        Self::new(url.to_string())
    }
}

impl From<EmbedImage> for RichEmbedImage {
    fn from(image: EmbedImage) -> Self {
        let rich = RichEmbedImage::new().url(image.url);
        match image.alt {
            Some(alt) => rich.description(alt),
            None => rich,
        }
    }
}

impl From<EmbedImage> for RichEmbedThumbnail {
    fn from(image: EmbedImage) -> Self {
        let rich = RichEmbedThumbnail::new().url(image.url);
        match image.alt {
            Some(alt) => rich.description(alt),
            None => rich,
        }
    }
}

/// The texts of one embed that Discord limits.
struct Texts<'a> {
    title: Option<&'a str>,
    description: Option<&'a str>,
    fields: Vec<(&'a str, &'a str)>,
    footer: Option<&'a str>,
    author: Option<&'a str>,
    /// Limited on their own, not counted in the total.
    image_alt: Option<&'a str>,
    thumbnail_alt: Option<&'a str>,
}

/// The characters Discord counts in `text`: leading and trailing
/// whitespace is trimmed first.
// discord: developers/resources/message.mdx, "Embed Limits": limits are
// inclusive and leading and trailing whitespace is not counted.
fn chars(text: &str) -> usize {
    text.trim().chars().count()
}

impl<'a> Texts<'a> {
    /// The texts of `embed`.
    fn of(embed: &'a RichEmbed) -> Self {
        Self {
            title: embed.title.as_deref(),
            description: embed.description.as_deref(),
            fields: embed
                .fields
                .iter()
                .flatten()
                .map(|field| (&*field.name, &*field.value))
                .collect(),
            footer: embed.footer.as_ref().and_then(|it| it.text.as_deref()),
            author: embed.author.as_ref().and_then(|it| it.name.as_deref()),
            image_alt: embed
                .image
                .as_ref()
                .and_then(|image| image.description.as_deref()),
            thumbnail_alt: embed
                .thumbnail
                .as_ref()
                .and_then(|thumbnail| thumbnail.description.as_deref()),
        }
    }

    fn total(&self) -> usize {
        let fields: usize = self
            .fields
            .iter()
            .map(|(name, value)| chars(name) + chars(value))
            .sum();
        [self.title, self.description, self.footer, self.author]
            .into_iter()
            .flatten()
            .map(chars)
            .sum::<usize>()
            + fields
    }

    /// Checks each text against its own limit, naming it under `prefix`
    /// (such as `embeds[1].`), and returns the total. The paths are only
    /// written out for an error: this runs before every send.
    fn check(&self, prefix: fmt::Arguments<'_>) -> Result<usize, ValidationError> {
        let limit =
            |path: fmt::Arguments<'_>, text: Option<&str>, limit: usize| match text.map(chars) {
                Some(count) if count > limit => Err(ValidationError::new(
                    format!("{prefix}{path}"),
                    "characters",
                    limit,
                    count,
                )),
                _ => Ok(()),
            };
        limit(format_args!("title"), self.title, MAX_TITLE_CHARS)?;
        limit(
            format_args!("description"),
            self.description,
            MAX_DESCRIPTION_CHARS,
        )?;
        if self.fields.len() > MAX_FIELDS {
            return Err(ValidationError::new(
                format!("{prefix}fields"),
                "fields",
                MAX_FIELDS,
                self.fields.len(),
            ));
        }
        for (index, (name, value)) in self.fields.iter().enumerate() {
            // discord: developers/resources/message.mdx, "Embed Field
            // Structure": both are required; Discord refuses empty ones.
            if name.trim().is_empty() || value.trim().is_empty() {
                return Err(ValidationError::invalid(
                    format!("{prefix}fields[{index}]"),
                    "an embed field needs a name and a value; use a zero-width space \
                     (`\\u{200b}`) for an empty one",
                ));
            }
            limit(
                format_args!("fields[{index}].name"),
                Some(name),
                MAX_FIELD_NAME_CHARS,
            )?;
            limit(
                format_args!("fields[{index}].value"),
                Some(value),
                MAX_FIELD_VALUE_CHARS,
            )?;
        }
        limit(format_args!("footer.text"), self.footer, MAX_FOOTER_CHARS)?;
        limit(format_args!("author.name"), self.author, MAX_AUTHOR_CHARS)?;
        // The schema's `maxLength` gives no trimming rule, so whitespace
        // counts here.
        for (path, alt) in [
            ("image.description", self.image_alt),
            ("thumbnail.description", self.thumbnail_alt),
        ] {
            let count = alt.map_or(0, |alt| alt.chars().count());
            if count > MAX_IMAGE_ALT_CHARS {
                return Err(ValidationError::new(
                    format!("{prefix}{path}"),
                    "characters",
                    MAX_IMAGE_ALT_CHARS,
                    count,
                ));
            }
        }
        Ok(self.total())
    }
}

/// Checks the embeds of one message: each against the limits of one
/// embed, then all of them against [`MAX_TOTAL_CHARS`].
pub(crate) fn validate_all(embeds: &[RichEmbed]) -> Result<(), ValidationError> {
    let mut total = 0;
    for (index, embed) in embeds.iter().enumerate() {
        total += Texts::of(embed).check(format_args!("embeds[{index}]."))?;
    }
    if total > MAX_TOTAL_CHARS {
        return Err(ValidationError::new(
            "embeds",
            "total characters",
            MAX_TOTAL_CHARS,
            total,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builders::Reply;

    fn json(embed: Embed) -> serde_json::Value {
        serde_json::to_value(RichEmbed::from(embed)).unwrap()
    }

    fn received(json: &str) -> MessageEmbed {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn an_embed_can_be_stored_and_read() {
        let embed = Embed::new()
            .title("Info")
            .url("https://example.com")
            .description("About \"it\"")
            .color(Color::BLURPLE)
            .timestamp(Timestamp::from_unix_millis(1_700_000_000_000).unwrap())
            .field("Members", "42")
            .inline_field("Online", "7")
            .footer(EmbedFooter::new("Anna").icon("https://example.com/a.png"))
            .author("Bot")
            .image(EmbedImage::new("https://example.com/i.png").description("A chart"))
            .thumbnail("https://example.com/t.png");
        let text = serde_json::to_string(&embed).unwrap();
        assert_eq!(serde_json::from_str::<Embed>(&text).unwrap(), embed);
        // By way of a value, as formats with their own document types do.
        let value = serde_json::to_value(&embed).unwrap();
        assert_eq!(value, json(embed.clone()), "the shape of a request");
        assert_eq!(serde_json::from_value::<Embed>(value).unwrap(), embed);

        let empty: Embed = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, Embed::new());
        assert_eq!(serde_json::to_string(&empty).unwrap(), "{}");
        assert!(serde_json::from_str::<Embed>(r#"{"title": 5}"#).is_err());
    }

    #[test]
    fn a_received_embed_can_be_sent_again() {
        let text = r#"{"type":"rich","title":"Info","description":"About","url":"https://example.com",
            "color":5793266,"timestamp":"1970-01-01T00:00:00+00:00",
            "fields":[{"name":"Members","value":"42"},{"name":"Online","value":"7","inline":true}],
            "footer":{"text":"Anna","icon_url":"https://example.com/a.png","proxy_icon_url":"https://x"},
            "author":{"name":"Bot","url":"https://example.com/bot"},
            "image":{"url":"https://example.com/i.png","proxy_url":"https://x","width":5,"height":5,
                "description":"A chart"},
            "thumbnail":{"url":"https://example.com/t.png"}}"#;
        let expected = Embed::new()
            .title("Info")
            .description("About")
            .url("https://example.com")
            .color(Color::BLURPLE)
            .timestamp(Timestamp::from_unix_millis(0).unwrap())
            .field("Members", "42")
            .inline_field("Online", "7")
            .footer(EmbedFooter::new("Anna").icon("https://example.com/a.png"))
            .author(EmbedAuthor::new("Bot").url("https://example.com/bot"))
            .image(EmbedImage::new("https://example.com/i.png").description("A chart"))
            .thumbnail("https://example.com/t.png");
        assert_eq!(Embed::from(received(text)), expected);
        // Nothing but what Discord insists on.
        assert_eq!(Embed::from(&received(r#"{"type":"link"}"#)), Embed::new());
    }

    #[test]
    fn fields_can_be_changed_by_their_place() {
        let names = |embed: &Embed| -> Vec<String> {
            embed.fields.iter().map(|f| f.name.to_string()).collect()
        };
        let embed = Embed::new().field("a", "1").field("b", "2").field("c", "3");
        assert_eq!(embed.field_index("b"), Some(1));
        assert_eq!(embed.field_index("B"), None);
        let field = |name: &str| EmbedField::new(name, "x");
        let embed = embed
            .insert_field(0, field("first"))
            .insert_field(99, field("last"))
            .replace_field(2, field("B"))
            .replace_field(99, field("nowhere"))
            .remove_field(1)
            .remove_field(99);
        assert_eq!(names(&embed), ["first", "B", "c", "last"]);
        assert_eq!(embed.clear_fields(), Embed::new());
    }

    #[test]
    fn every_part_lands_in_the_request_shape() {
        let embed = Embed::new()
            .title("Info")
            .description("About the server")
            .url("https://example.com")
            .color(Color::BLURPLE)
            .timestamp(Timestamp::from_unix_millis(0).unwrap())
            .field("Members", "42")
            .inline_field("Online", "7")
            .footer(EmbedFooter::new("Requested by Anna").icon("https://example.com/a.png"))
            .author(
                EmbedAuthor::new("Bot")
                    .icon("https://example.com/b.png")
                    .url("https://example.com/bot"),
            )
            .image("attachment://chart.png")
            .thumbnail("https://example.com/t.png");
        assert_eq!(
            json(embed),
            serde_json::json!({
                "title": "Info",
                "description": "About the server",
                "url": "https://example.com",
                "color": 0x5865F2,
                "timestamp": "1970-01-01T00:00:00.000+00:00",
                "fields": [
                    {"name": "Members", "value": "42"},
                    {"name": "Online", "value": "7", "inline": true},
                ],
                "footer": {"text": "Requested by Anna", "icon_url": "https://example.com/a.png"},
                "author": {
                    "name": "Bot",
                    "icon_url": "https://example.com/b.png",
                    "url": "https://example.com/bot",
                },
                "image": {"url": "attachment://chart.png"},
                "thumbnail": {"url": "https://example.com/t.png"},
            })
        );
    }

    #[test]
    fn images_carry_their_alt_text_as_description() {
        let embed = Embed::new()
            .image(EmbedImage::new("attachment://chart.png").description("Votes per option"))
            .thumbnail(
                EmbedImage::new(String::from("https://example.com/t.png")).description("Logo"),
            );
        assert_eq!(
            json(embed),
            serde_json::json!({
                "image": {"url": "attachment://chart.png", "description": "Votes per option"},
                "thumbnail": {"url": "https://example.com/t.png", "description": "Logo"},
            })
        );
        let plain = Embed::new()
            .image(Str::from("https://example.com/i.png"))
            .thumbnail(EmbedImage::new("https://example.com/t.png"));
        assert_eq!(
            json(plain),
            serde_json::json!({
                "image": {"url": "https://example.com/i.png"},
                "thumbnail": {"url": "https://example.com/t.png"},
            })
        );
    }

    #[test]
    fn alt_text_is_limited_on_its_own() {
        let alt = "x".repeat(MAX_IMAGE_ALT_CHARS);
        let embed = Embed::new()
            .image(EmbedImage::new("https://example.com/i.png").description(alt.clone()))
            .thumbnail(EmbedImage::new("https://example.com/t.png").description(alt.clone()));
        embed.validate().unwrap();
        assert_eq!(embed.total_chars(), 0, "alt text is not in the total");

        let over = format!("{alt} ");
        let error = Embed::new()
            .thumbnail(EmbedImage::new("https://example.com/t.png").description(over.clone()))
            .validate()
            .unwrap_err();
        assert_eq!(error.path, "thumbnail.description");
        assert_eq!(
            (error.limit, error.actual),
            (MAX_IMAGE_ALT_CHARS, MAX_IMAGE_ALT_CHARS + 1)
        );

        let reply = Reply::from(
            Embed::new()
                .image(EmbedImage::new("https://example.com/i.png").description(over.clone())),
        );
        let error = reply.validate().unwrap_err();
        assert_eq!(error.path, "embeds[0].image.description");
        let thumbnail = EmbedImage::new("https://example.com/t.png").description(over);
        let error = Reply::from(Embed::new().thumbnail(thumbnail))
            .validate()
            .unwrap_err();
        assert_eq!(error.path, "embeds[0].thumbnail.description");
    }

    #[test]
    fn an_empty_embed_sends_nothing_and_plain_text_parts_convert() {
        assert_eq!(json(Embed::new()), serde_json::json!({}));
        assert_eq!(
            json(Embed::new().footer("Page 2").author(String::from("Anna"))),
            serde_json::json!({"footer": {"text": "Page 2"}, "author": {"name": "Anna"}})
        );
        let field = EmbedField::new("Über", "Ja").inline().inline_if(false);
        assert_eq!(
            json(Embed::new().add_field(field)),
            serde_json::json!({"fields": [{"name": "Über", "value": "Ja"}]})
        );
    }

    #[test]
    fn each_limit_names_the_part_that_broke_it() {
        let over = |limit: usize| "x".repeat(limit + 1);
        let cases = [
            (Embed::new().title(over(256)), "title", 256),
            (Embed::new().description(over(4096)), "description", 4096),
            (Embed::new().field(over(256), "v"), "fields[0].name", 256),
            (
                Embed::new().field("a", "b").field("n", over(1024)),
                "fields[1].value",
                1024,
            ),
            (Embed::new().footer(over(2048)), "footer.text", 2048),
            (Embed::new().author(over(256)), "author.name", 256),
        ];
        for (embed, path, limit) in cases {
            let error = embed.validate().unwrap_err();
            assert_eq!((error.path.as_str(), error.limit), (path, limit));
            assert_eq!(error.actual, limit + 1);
            // A message reads the texts back from its request body.
            let error = Reply::from(embed).validate().unwrap_err();
            assert_eq!(
                (error.path, error.limit),
                (format!("embeds[0].{path}"), limit)
            );
            assert_eq!(error.actual, limit + 1);
        }
        let many = Embed::new().fields((0..26).map(|i| EmbedField::new(i.to_string(), "v")));
        let error = many.validate().unwrap_err();
        assert_eq!((error.path.as_str(), error.actual), ("fields", 26));
        let error = Reply::from(many).validate().unwrap_err();
        assert_eq!(
            (error.path.as_str(), error.actual),
            ("embeds[0].fields", 26)
        );
        // At the limit is fine, and surrounding whitespace is not counted.
        let padded = format!("  {}\n", "x".repeat(256));
        Embed::new().title(padded).validate().unwrap();
    }

    #[test]
    fn one_embed_over_the_total_fails() {
        let embed = Embed::new()
            .description("x".repeat(4096))
            .footer("x".repeat(2000));
        assert_eq!(embed.total_chars(), 6096);
        let error = embed.validate().unwrap_err();
        assert_eq!((error.path.as_str(), error.actual), ("embed", 6096));
    }

    #[test]
    fn a_reply_checks_every_embed_and_their_total() {
        let bad = Reply::new()
            .embed(Embed::new().title("ok"))
            .embed(Embed::new().field("n", "x".repeat(1025)));
        assert_eq!(
            bad.validate().unwrap_err().to_string(),
            "embeds[1].fields[0].value: characters is 1025, the limit is 1024"
        );
        let big = || Embed::new().description("x".repeat(4000));
        Reply::new().embed(big()).validate().unwrap();
        let error = Reply::new()
            .embed(big())
            .embed(big())
            .validate()
            .unwrap_err();
        assert_eq!((error.path.as_str(), error.actual), ("embeds", 8000));
        // A hand-built request type is checked the same way.
        let raw = RichEmbed::new().title("x".repeat(257));
        let error = Reply::new().embed(raw).validate().unwrap_err();
        assert_eq!(error.path, "embeds[0].title");
    }

    #[test]
    fn an_embed_is_a_reply_of_its_own() {
        let embed = || Embed::new().title("Hi");
        assert_eq!(Reply::from(embed()), Reply::new().embed(embed()));
        assert_eq!(
            Reply::from(RichEmbed::from(embed())),
            Reply::new().embed(embed())
        );
    }
}

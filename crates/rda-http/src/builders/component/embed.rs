//! Link previews made of components, for the pages of a website.

use rda_model::component::{ButtonStyleType, MenuActionItemStyle};

use super::{Component, Container, ValidationError, validate_message};

// discord: developers/link-previews/component-embeds.mdx, "Adding the
// Payload": 3,000 bytes, in which an escape sequence counts at its full length.
/// The longest JSON of a [`ComponentEmbed`], in bytes.
pub const MAX_COMPONENT_EMBED_BYTES: usize = 3000;

// discord: developers/link-previews/component-embeds.mdx, "Compatible
// Components": 10 media gallery items across the entire embed.
/// The most media gallery items in a [`ComponentEmbed`], counted across all
/// its galleries. Thumbnails do not count.
pub const MAX_COMPONENT_EMBED_MEDIA: usize = 10;

// discord: developers/link-previews/component-embeds.mdx, "Media".
/// The longest URL of an image or video in a [`ComponentEmbed`], in
/// characters.
const MAX_MEDIA_URL_CHARS: usize = 2048;

/// The preview Discord shows for a link to a page of your website, built from
/// components instead of a title, a text and a picture.
///
/// This is for a website, not for a message: put [`script`](Self::script)
/// into the `<head>` of the page. When somebody posts a link to the page,
/// Discord reads it from there. A bot that has a website, such as a dashboard
/// or a leaderboard, can show the same [`Container`] in both.
///
/// The container can hold action rows, sections, text displays, media
/// galleries, separators and collapsibles, with at most 40 components in all.
/// What it cannot have is anything that needs a bot to answer:
///
/// - Buttons and the items of an overflow menu are links.
/// - There are no select menus and no files.
/// - Images and videos are at `http` or `https` addresses that Discord can
///   reach, not `attachment://` ones.
///
/// Give the page Open Graph tags (`og:title`, `og:description`, `og:image`) as
/// well: Discord shows them when it cannot show the components. It has to
/// find all of it in the HTML your server sends, since it runs no scripts, and
/// gives up after ten seconds, images included. Its [Embed Debugger] shows
/// what it makes of a page.
///
/// A message with such a preview has it as an embed of the type
/// [`Components`](rda_model::message::EmbedType::Components).
///
/// [Embed Debugger]: https://discord.com/developers/embeds
///
/// # Examples
///
/// ```
/// use rda_http::builders::component::{Button, Component, ComponentEmbed, Container};
///
/// let card = Container::empty()
///     .component(Component::text("# Leaderboard\n1. Ada\n2. Grace"))
///     .component(Component::row([Button::link("All ranks", "https://example.com/ranks")]));
/// let head = format!("<title>Leaderboard</title>{}", ComponentEmbed::new(card).script()?);
/// assert!(head.contains(r#"<script id="discord:component-embed" type="application/json">"#));
/// # Ok::<(), rda_http::builders::ValidationError>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct ComponentEmbed {
    container: Container,
}

impl ComponentEmbed {
    /// A preview that shows `container`.
    pub fn new(container: Container) -> Self {
        Self { container }
    }

    /// The preview as a `<script>` element for the `<head>` of the page.
    ///
    /// Safe with texts from users: nothing in them can end the element. In a
    /// page that is served as XHTML, use a [`link`](Self::link) instead.
    ///
    /// # Errors
    ///
    /// The first rule broken, as for [`json`](Self::json).
    pub fn script(&self) -> Result<String, ValidationError> {
        Ok(format!(
            r#"<script id="discord:component-embed" type="application/json">{}</script>"#,
            self.json()?
        ))
    }

    /// The preview as JSON, to serve at an address of its own that the page
    /// names with a [`link`](Self::link).
    ///
    /// # Errors
    ///
    /// The first rule broken, naming the component by its path, such as
    /// `component.components[1].components[0]`: a component that a preview
    /// cannot have, one of the limits of messages
    /// ([`validate_message`]), more than
    /// [`MAX_COMPONENT_EMBED_MEDIA`] items in media galleries, or more than
    /// [`MAX_COMPONENT_EMBED_BYTES`] of JSON.
    pub fn json(&self) -> Result<String, ValidationError> {
        let component = Component::Container(self.container.clone());
        validate_message(std::slice::from_ref(&component), true).map_err(|mut error| {
            // A message has a list of components, a preview only the one.
            if let Some(rest) = error.path.strip_prefix("components[0]") {
                error.path = format!("component{rest}");
            }
            error
        })?;
        let mut media = 0;
        check(&component, "component", &mut media)?;
        if media > MAX_COMPONENT_EMBED_MEDIA {
            return Err(ValidationError::new(
                "component",
                "media gallery items across the preview",
                MAX_COMPONENT_EMBED_MEDIA,
                media,
            ));
        }
        let json = rda_model::json::to_vec(&Payload { component })
            .ok()
            .and_then(|json| String::from_utf8(json).ok())
            .ok_or_else(|| {
                ValidationError::invalid("component", "a raw component is not valid JSON")
            })?;
        // `</script>` would end the element, and `<!--` with a later
        // `<script` would keep its end from being seen. A `<` is only ever
        // inside a text here, where both can be escaped.
        let json = json.replace("</", "<\\/").replace("<!", "\\u003c!");
        if json.len() > MAX_COMPONENT_EMBED_BYTES {
            return Err(ValidationError::new(
                "component",
                "bytes of JSON in a link preview",
                MAX_COMPONENT_EMBED_BYTES,
                json.len(),
            ));
        }
        Ok(json)
    }

    /// A `<link>` element for the `<head>` of the page, which names the
    /// address where your server answers with the [`json`](Self::json).
    ///
    /// `url` starts with `https://` and is on the host of the page, on a
    /// subdomain of it, or on its parent domain; Discord ignores any other.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::component::ComponentEmbed;
    ///
    /// assert_eq!(
    ///     ComponentEmbed::link("https://example.com/embed.json?page=1&top=10"),
    ///     r#"<link rel="discord:component-embed" type="application/json" href="https://example.com/embed.json?page=1&amp;top=10">"#
    /// );
    /// ```
    pub fn link(url: &str) -> String {
        let href = url
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!(r#"<link rel="discord:component-embed" type="application/json" href="{href}">"#)
    }
}

/// `{"component": container}`.
struct Payload {
    component: Component,
}

impl serde_core::Serialize for Payload {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry("component", &self.component)?;
        map.end()
    }
}

/// Checks that a preview can have `component` and what is inside, and counts
/// the items of media galleries. Limits and places are checked already.
// discord: developers/link-previews/component-embeds.mdx, "Compatible
// Components" and "Media".
fn check(component: &Component, path: &str, media: &mut usize) -> Result<(), ValidationError> {
    let children = |children: &[Component], path: &str, media: &mut usize| {
        children.iter().enumerate().try_for_each(|(index, child)| {
            check(child, &format!("{path}.components[{index}]"), media)
        })
    };
    match component {
        Component::Container(container) => children(&container.children, path, media),
        Component::ActionRow(row) => children(&row.components, path, media),
        Component::Section(section) => {
            check(&section.accessory, &format!("{path}.accessory"), media)
        }
        Component::Collapsible(collapsible) => {
            let items = collapsible.items.iter().enumerate();
            for (index, item) in items {
                children(&item.children, &format!("{path}.items[{index}]"), media)?;
            }
            Ok(())
        }
        Component::Button(button) if button.style != ButtonStyleType::Link => {
            Err(ValidationError::invalid(path, ONLY_LINKS))
        }
        Component::OverflowMenu(menu) => menu
            .items(path)
            .find(|(_, item)| item.style != MenuActionItemStyle::Link)
            .map_or(Ok(()), |(path, _)| {
                Err(ValidationError::invalid(path, ONLY_LINKS))
            }),
        Component::Thumbnail(thumbnail) => check_url(&thumbnail.url, path),
        Component::MediaGallery(gallery) => {
            *media += gallery.items.len();
            let items = gallery.items.iter().enumerate();
            for (index, item) in items {
                check_url(&item.url, &format!("{path}.items[{index}]"))?;
            }
            Ok(())
        }
        Component::Select(_) => Err(ValidationError::invalid(
            path,
            "a link preview cannot have a select menu, as no bot gets the choice; use links",
        )),
        Component::File(_) => Err(ValidationError::invalid(
            path,
            "a link preview cannot have a file; use a button that links to it",
        )),
        Component::Button(_)
        | Component::TextDisplay(_)
        | Component::Separator(_)
        | Component::Raw(_) => Ok(()),
    }
}

/// What is wrong with a button or menu item that has a custom ID or a SKU.
const ONLY_LINKS: &str =
    "in a link preview, buttons and menu items must be links, as no bot gets the click";

fn check_url(url: &str, path: &str) -> Result<(), ValidationError> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(ValidationError::invalid(
            path,
            "an image or video in a link preview needs a URL that starts with https:// or http://",
        ));
    }
    let chars = url.chars().count();
    if chars > MAX_MEDIA_URL_CHARS {
        return Err(ValidationError::new(
            path,
            "characters of a media URL",
            MAX_MEDIA_URL_CHARS,
            chars,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        Button, Collapsible, CollapsibleItem, FileDisplay, MediaGallery, MediaItem, MenuItem,
        OverflowMenu, Section, Select, SelectKind, Separator, Thumbnail,
    };
    use super::*;
    use crate::builders::ValidationKind;

    fn with(component: impl Into<Component>) -> ComponentEmbed {
        ComponentEmbed::new(Container::empty().component(component))
    }

    fn gallery(items: usize) -> MediaGallery {
        MediaGallery::new((0..items).map(|_| MediaItem::new("https://example.com/1.png")))
    }

    #[test]
    fn the_json_is_what_discord_documents() {
        let site = "https://example.com";
        let card = Container::empty()
            .component(Section::new(["# New version"], Button::link("Open", site)))
            .component(gallery(1))
            .component(Separator::new())
            .component(Component::row([Button::link("Store", site)]))
            .component(Section::new(
                ["Who?"],
                Thumbnail::new("http://example.com/2.png"),
            ))
            .component(Collapsible::new([CollapsibleItem::new(
                "Changes",
                [Component::row([OverflowMenu::new([MenuItem::link(
                    "Notes", site,
                )])])],
            )]));
        let json = ComponentEmbed::new(card.clone()).json().unwrap();
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"component": Component::Container(card)})
        );
        assert_eq!(json["component"]["type"], 17);
        assert_eq!(
            json["component"]["components"][0]["accessory"],
            serde_json::json!({"type": 2, "style": 5, "label": "Open", "url": site})
        );
    }

    #[test]
    fn a_text_cannot_leave_the_script_element() {
        let text = "</script><script>alert(1)</script><!-- <@1>";
        let script = with(Component::text(text)).script().unwrap();
        let inside = script
            .strip_prefix(r#"<script id="discord:component-embed" type="application/json">"#)
            .and_then(|rest| rest.strip_suffix("</script>"))
            .unwrap();
        assert!(!inside.contains("</") && !inside.contains("<!"), "{inside}");
        let json: serde_json::Value = serde_json::from_str(inside).unwrap();
        assert_eq!(json["component"]["components"][0]["content"], text);
    }

    #[test]
    fn what_needs_a_bot_is_refused_with_its_path() {
        let cases: [(ComponentEmbed, &str); 7] = [
            (
                with(Component::row([Button::primary("Buy", "buy")])),
                "component.components[0].components[0]",
            ),
            (
                with(Section::new(
                    ["Hi"],
                    Button::premium(rda_model::id::SkuId::new(1).unwrap()),
                )),
                "component.components[0].accessory",
            ),
            (
                with(Component::row([OverflowMenu::new([
                    MenuItem::link("Site", "https://example.com"),
                    MenuItem::new("Kick", "kick"),
                ])])),
                "component.components[0].components[0].groups[0].components[1]",
            ),
            (
                with(Component::row([Select::new("who", SelectKind::User)])),
                "component.components[0].components[0]",
            ),
            (
                with(FileDisplay::new("attachment://notes.txt")),
                "component.components[0]",
            ),
            (
                with(MediaGallery::new([MediaItem::new("attachment://cat.png")])),
                "component.components[0].items[0]",
            ),
            (
                with(Collapsible::new([CollapsibleItem::new(
                    "More",
                    [Section::new(["Hi"], Thumbnail::new("/cat.png"))],
                )])),
                "component.components[0].items[0].components[0].accessory",
            ),
        ];
        for (embed, path) in cases {
            let error = embed.json().unwrap_err();
            assert_eq!(error.path, path, "{error}");
            assert_eq!(error.kind(), ValidationKind::Invalid, "{error}");
        }
    }

    #[test]
    fn limits_hold_for_the_whole_preview() {
        let two = |first, second| {
            let card = Container::empty()
                .component(gallery(first))
                .component(gallery(second));
            ComponentEmbed::new(card).json()
        };
        assert!(two(4, 6).is_ok());
        let error = two(5, 6).unwrap_err();
        assert_eq!((error.actual, error.limit), (11, 10), "{error}");

        // `{"component":{"type":17,"components":[{"type":10,"content":".."}]}}`
        let around = with(Component::text("x")).json().unwrap().len() - 1;
        let fits = "x".repeat(MAX_COMPONENT_EMBED_BYTES - around);
        assert_eq!(
            with(Component::text(fits.as_str())).json().unwrap().len(),
            3000
        );
        let error = with(Component::text(format!("{fits}x")))
            .json()
            .unwrap_err();
        assert_eq!((error.actual, error.limit), (3001, 3000), "{error}");
        // An escape counts at its full length.
        let escaped = fits.replacen("xx", "</", 1);
        assert_eq!(
            with(Component::text(escaped)).json().unwrap_err().actual,
            3001
        );

        let long = format!("https://example.com/{}", "x".repeat(2048));
        let error = with(MediaGallery::new([MediaItem::new(long)]))
            .json()
            .unwrap_err();
        assert_eq!(error.limit, 2048, "{error}");
        // The rules of messages hold too.
        let error = with(Component::text("")).json().unwrap_err();
        assert_eq!(error.path, "component.components[0]", "{error}");
    }
}

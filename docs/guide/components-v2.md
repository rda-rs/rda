# Components V2 layouts

## Components V2

Components V2 lay a whole message out with components: text blocks,
boxes, images and files take the place of `content` and embeds. The
builders live in `rda::builders::component`; `Container` and `Section`
are also in the prelude.

| Component | Builder | What it shows |
|---|---|---|
| Text display | `Component::text("**Markdown**")` | A block of Markdown text |
| Container | `Container::new([..]).accent_color(Color::BLURPLE)` | A box around other components with an optional colored bar, like an embed; `.spoiler()` blurs it |
| Collapsible | `Collapsible::new([CollapsibleItem::new("Label", [..])])` | Up to ten items users click to see what is inside |
| Section | `Section::new(["text", ..], accessory)` | One to three texts next to a thumbnail, a button or an overflow menu |
| Thumbnail | `Thumbnail::new(url).description("alt text")` | A small image, as a section's accessory; `.size(..)` picks one of five sizes |
| Media gallery | `MediaGallery::new([MediaItem::new(url).description("alt text")])` | One to ten images or videos |
| File | `FileDisplay::new("report.pdf")` | A file uploaded with the same message |
| Separator | `Separator::new()`, `.large()`, `.invisible()` | Space between components, with a line unless invisible |

Action rows with buttons and select menus work in V2 messages too, at the
top or inside a container.

```rust
# let (ctx, logo_url): (Ctx, String) = any();
use rda::builders::component::{Separator, Thumbnail};

let notes = Container::new([
    Component::from(Section::new(
        ["# Version 1.4", "Faster startup and fewer pings."],
        Thumbnail::new(logo_url).description("The project logo"),
    )),
    Separator::new().large().into(),
    Component::text("**Fixed**\n- Duplicate pings"),
    Section::new(
        ["Read the whole changelog."],
        Button::link("Changelog", "https://github.com/rda-rs/rda"),
    )
    .into(),
])
.accent_color(Color::BLURPLE);

ctx.reply(Reply::new().component(notes)).await?;
```

A container takes a list of one type, so mixed components go through
`Component::from(..)` or `.into()`.

### Overflow menus

An overflow menu is a button that opens a menu of up to eight actions. It
sits next to buttons in an action row, or beside the text of a section:

```rust
use rda::builders::component::{MenuItem, OverflowMenu};

let actions = Component::row([
    Component::from(Button::primary("Mute", "case:mute")),
    OverflowMenu::new([MenuItem::new("Kick", "case:kick"), MenuItem::danger("Ban", "case:ban")])
        .group("More", [MenuItem::link("Rules", "https://example.com/rules")])
        .into(),
]);
```

Choosing an item works like clicking a button: a `#[component]` handler
receives it by its custom ID.

### Rules of a V2 message

**The `IS_COMPONENTS_V2` flag.** A reply with any of these components is
sent with the `IS_COMPONENTS_V2` message flag; RDA sets it for you
(`reply.is_v2()` tells whether it will). Setting the flag changes the
message's rules, and RDA checks them before sending:

- No `content`, embeds or poll: put text in text displays and containers.
- Attachments are not shown by themselves; show each with a
  `FileDisplay`, a `MediaGallery` item or a `Thumbnail` pointing at
  `attachment://<filename>`:

  ```rust
  # let text = String::new();
  use rda::builders::component::FileDisplay;

  Reply::new()
      .component(Component::text("Your report is ready:"))
      .component(FileDisplay::new("report.txt"))
      .file(Upload::bytes("report.txt", text.into_bytes()))
  ```

  Debug builds log a warning when no component of a new message shows a
  file, or when one refers to a file the message does not have.

- Up to 40 components in all, nested ones and section texts included,
  and up to 4000 characters across all text displays.
- Buttons and overflow menus sit in action rows or as a section's
  accessory, select menus
  in action rows, thumbnails only as an accessory; a container holds no
  other container.
- Alt text (`.description(..)`) of thumbnails and gallery items has up to
  1024 characters.

Discord never removes the flag again: an edit of a V2 message must stay
V2, and an edit that turns a classic message into V2 clears its content
and embeds. The [`components_v2`](../../examples/examples/components_v2.rs)
example shows a release note, a gallery and a file report.

### Media that others uploaded

If your bot posts media that others uploaded, check what Discord's scan
found, and take the message down if you do not want it there:

```rust
use rda::model::component::UnfurledMedia;

fn must_go(media: &UnfurledMedia) -> bool {
    let scan = media.content_scan_metadata.as_ref();
    scan.is_some_and(|scan| scan.is_flagged())
}
```

Look at the message you sent, and again at each `MessageUpdate` of it: a
scan can end after the message was sent. `scan.flags` names what was
found (`ContentScanFlags`).

## Links to your website

When somebody posts a link to a page of your website, Discord shows a preview
of it. Build that from components, too, and put it into the page's `<head>`:

```rust
use rda::http::builders::component::ComponentEmbed;

fn page_head(ranks: &str) -> Result<String> {
    let card = Container::empty()
        .component(Component::text(format!("# Leaderboard\n{ranks}")))
        .component(Component::row([
            Button::link("All ranks", "https://example.com/ranks"),
        ]));
    Ok(ComponentEmbed::new(card).script()?)
}
```

Buttons can only be links there, and images need an `https://` address. Keep
the page's `og:title` and `og:description`: Discord falls back to them.

## Accessibility

People using a screen reader hear an image's alt text and a button's
label. RDA checks every reply before sending it and, in debug builds,
logs a warning for:

- an attached image (`.png`, `.jpg`, `.gif`, `.webp`, `.avif`) or a
  thumbnail without a description: add `.description("...")`;
- a button or select option label with only emoji, such as `👍`: put a
  word in the label and keep the emoji with `.emoji("👍")`.

```rust
Reply::new()
    .file(Upload::path("chart.png")?.description("Sign-ups per week"))
    .component(Component::row([
        Button::primary("Like", "like").emoji("👍"),
    ]))
```

`Client::from_env()?.strict_accessibility()` turns the warnings into
errors (nothing is sent), which is useful in tests and CI.
`Reply::accessibility_issues()` lists the problems without sending.

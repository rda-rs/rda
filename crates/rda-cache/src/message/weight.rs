//! Estimates of the heap memory behind the parts of a message, for the
//! byte budget of the message cache.
//!
//! They count the elements of the lists at their real size and the text
//! that does not fit into its place, which is nearly all of a message.
//! Fields the library does not know and the allocator's own overhead are
//! left out.

use rda_model::component::{
    ActionRowChild, ActionRowComponent, ButtonComponent, CollapsibleChild, CollapsibleComponent,
    ContainerChild, ContainerComponent, FileComponent, MediaGalleryComponent, MessageComponent,
    SectionAccessory, SectionComponent, UnfurledMedia,
};
use rda_model::message::{MessageAttachment, MessageEmbed, MessageSnapshot, Poll, PollMedia};
use rda_model::str::Str;

/// The longest text a [`Str`] holds in place, without the heap.
const IN_PLACE: usize = size_of::<Str>();

/// The heap of the parts of a component that are not measured (the choices
/// of a user, role or channel menu, the groups of an overflow menu).
const SMALL_PART: usize = 128;

fn text(value: &Str) -> usize {
    if value.len() > IN_PLACE {
        value.len()
    } else {
        0
    }
}

fn texts<const N: usize>(values: [&Option<Str>; N]) -> usize {
    values
        .into_iter()
        .map(|value| value.as_ref().map_or(0, text))
        .sum()
}

/// The list itself, at its elements' size, and what `heap` says each of
/// them holds.
fn list<T>(items: &[T], heap: impl Fn(&T) -> usize) -> usize {
    size_of_val(items) + items.iter().map(heap).sum::<usize>()
}

/// The heap of `embeds`, with the list.
pub(super) fn embeds(embeds: &[MessageEmbed]) -> usize {
    list(embeds, embed)
}

fn embed(embed: &MessageEmbed) -> usize {
    let mut bytes = texts([&embed.title, &embed.description, &embed.url, &embed.kind]);
    if let Some(fields) = &embed.fields {
        bytes += list(fields, |field| text(&field.name) + text(&field.value));
    }
    if let Some(author) = &embed.author {
        bytes +=
            text(&author.name) + texts([&author.url, &author.icon_url, &author.proxy_icon_url]);
    }
    if let Some(footer) = &embed.footer {
        bytes += text(&footer.text) + texts([&footer.icon_url, &footer.proxy_icon_url]);
    }
    if let Some(provider) = &embed.provider {
        bytes += texts([&provider.name, &provider.url]);
    }
    for image in [&embed.image, &embed.thumbnail].into_iter().flatten() {
        bytes += texts([
            &image.content_type,
            &image.description,
            &image.placeholder,
            &image.proxy_url,
            &image.url,
        ]);
    }
    if let Some(video) = &embed.video {
        bytes += texts([
            &video.content_type,
            &video.description,
            &video.placeholder,
            &video.proxy_url,
            &video.url,
        ]);
    }
    if let Some(audio) = &embed.audio {
        bytes += texts([
            &audio.content_type,
            &audio.description,
            &audio.proxy_url,
            &audio.url,
        ]);
    }
    if let Some(containers) = &embed.components {
        bytes += list(containers, container);
    }
    bytes
}

/// The heap of `components`, with the list and everything nested in them.
pub(super) fn components(components: &[MessageComponent]) -> usize {
    list(components, |component| match component {
        MessageComponent::ActionRow(row) => action_row(row),
        MessageComponent::Collapsible(found) => collapsible(found),
        MessageComponent::Container(found) => container(found),
        MessageComponent::File(found) => size_of::<FileComponent>() + file(found),
        MessageComponent::MediaGallery(found) => gallery(found),
        MessageComponent::Section(found) => size_of::<SectionComponent>() + section(found),
        MessageComponent::TextDisplay(found) => text(&found.content),
        MessageComponent::Separator(_) => 0,
        _ => SMALL_PART,
    })
}

fn container(container: &ContainerComponent) -> usize {
    list(&container.components, |child| match child {
        ContainerChild::ActionRow(row) => action_row(row),
        ContainerChild::Collapsible(found) => collapsible(found),
        ContainerChild::File(found) => size_of::<FileComponent>() + file(found),
        ContainerChild::MediaGallery(found) => gallery(found),
        ContainerChild::Section(found) => size_of::<SectionComponent>() + section(found),
        ContainerChild::TextDisplay(found) => text(&found.content),
        ContainerChild::Separator(_) => 0,
        _ => SMALL_PART,
    })
}

fn collapsible(collapsible: &CollapsibleComponent) -> usize {
    list(&collapsible.items, |item| {
        text(&item.label)
            + texts([&item.description])
            + list(&item.components, |child| match child {
                CollapsibleChild::ActionRow(row) => action_row(row),
                CollapsibleChild::File(found) => file(found),
                CollapsibleChild::MediaGallery(found) => gallery(found),
                CollapsibleChild::Section(found) => section(found),
                CollapsibleChild::TextDisplay(found) => text(&found.content),
                CollapsibleChild::Separator(_) => 0,
                _ => SMALL_PART,
            })
    })
}

fn action_row(row: &ActionRowComponent) -> usize {
    list(&row.components, |child| match child {
        ActionRowChild::Button(found) => button(found),
        ActionRowChild::StringSelect(select) => {
            text(&select.custom_id)
                + texts([&select.placeholder])
                + list(&select.options, |option| {
                    text(&option.label) + text(&option.value) + texts([&option.description])
                })
        }
        _ => SMALL_PART,
    })
}

fn button(button: &ButtonComponent) -> usize {
    texts([&button.custom_id, &button.label, &button.url])
}

fn section(section: &SectionComponent) -> usize {
    let accessory = match &section.accessory {
        SectionAccessory::Button(found) => button(found),
        SectionAccessory::Thumbnail(found) => media(&found.media) + texts([&found.description]),
        _ => SMALL_PART,
    };
    accessory + list(&section.components, |found| text(&found.content))
}

fn gallery(gallery: &MediaGalleryComponent) -> usize {
    list(&gallery.items, |item| {
        media(&item.media) + texts([&item.description])
    })
}

fn file(file: &FileComponent) -> usize {
    media(&file.file) + texts([&file.name])
}

fn media(media: &UnfurledMedia) -> usize {
    text(&media.url) + texts([&media.content_type, &media.placeholder, &media.proxy_url])
}

/// The heap of the messages a forward carries, with the list.
pub(super) fn snapshots(snapshots: &[MessageSnapshot]) -> usize {
    list(snapshots, |snapshot| {
        let message = &snapshot.message;
        text(&message.content)
            + embeds(&message.embeds)
            + components(&message.components)
            + list(&message.attachments, attachment)
            + size_of_val(&*message.mentions)
            + size_of_val(&*message.mention_roles)
            + message.sticker_items.as_deref().map_or(0, size_of_val)
            + message.stickers.as_deref().map_or(0, size_of_val)
    })
}

fn attachment(attachment: &MessageAttachment) -> usize {
    text(&attachment.filename)
        + text(&attachment.url)
        + text(&attachment.proxy_url)
        + texts([
            &attachment.content_type,
            &attachment.description,
            &attachment.placeholder,
            &attachment.title,
            &attachment.waveform,
        ])
}

/// The heap of `poll`, without the poll itself.
pub(super) fn poll(poll: &Poll) -> usize {
    let media = |media: &PollMedia| texts([&media.text]);
    media(&poll.question)
        + list(&poll.answers, |answer| media(&answer.poll_media))
        + poll
            .results
            .as_ref()
            .map_or(0, |results| size_of_val(&*results.answer_counts))
}

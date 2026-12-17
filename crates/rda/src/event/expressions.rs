//! What changed in a guild's emoji or sticker list: Discord sends the
//! whole new list, and these helpers compare it with the cached one.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use rda_model::guild::{Emoji, GuildSticker};

use super::{GuildEmojisUpdate, GuildStickersUpdate};

/// The items of `new` whose ID `old` lacks, in the order of `new`.
fn added<'a, T, K: Eq + Hash>(old: &[Arc<T>], new: &'a [T], id: impl Fn(&T) -> K) -> Vec<&'a T> {
    let old: HashSet<K> = old.iter().map(|item| id(item)).collect();
    new.iter().filter(|item| !old.contains(&id(item))).collect()
}

/// The items of `old` whose ID `new` lacks, in the order of `old`.
fn removed<'a, T, K: Eq + Hash>(
    old: &'a [Arc<T>],
    new: &[T],
    id: impl Fn(&T) -> K,
) -> Vec<&'a Arc<T>> {
    let new: HashSet<K> = new.iter().map(&id).collect();
    old.iter().filter(|item| !new.contains(&id(item))).collect()
}

/// The items in both lists that differ, as `(old, new)` pairs in the
/// order of `new`.
fn changed<'a, T: PartialEq, K: Eq + Hash>(
    old: &'a [Arc<T>],
    new: &'a [T],
    id: impl Fn(&T) -> K,
) -> Vec<(&'a Arc<T>, &'a T)> {
    let old: HashMap<K, &Arc<T>> = old.iter().map(|item| (id(item), item)).collect();
    new.iter()
        .filter_map(|item| {
            let before = old.get(&id(item))?;
            (***before != *item).then_some((*before, item))
        })
        .collect()
}

impl GuildEmojisUpdate {
    /// The emojis the guild has now and did not have before (created), in
    /// the order of the new list. Empty when there is no old list.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder.on(async |update: GuildEmojisUpdate| {
    ///     for emoji in update.added() {
    ///         println!("new emoji :{}:", emoji.name);
    ///     }
    ///     for emoji in update.removed() {
    ///         println!("deleted emoji :{}:", emoji.name);
    ///     }
    ///     for (old, new) in update.changed() {
    ///         println!("emoji :{}: is now :{}:", old.name, new.name);
    ///     }
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn added(&self) -> Vec<&Emoji> {
        self.old.as_ref().map_or_else(Vec::new, |old| {
            added(old, &self.new.emojis, |emoji| emoji.id)
        })
    }

    /// The emojis the guild had before and no longer has (deleted), in
    /// the order of the old list (by ID). Empty when there is no old list.
    pub fn removed(&self) -> Vec<&Arc<Emoji>> {
        self.old.as_ref().map_or_else(Vec::new, |old| {
            removed(old, &self.new.emojis, |emoji| emoji.id)
        })
    }

    /// The emojis in both lists whose data differs (renamed, or their
    /// roles or availability changed), as `(old, new)` pairs in the order
    /// of the new list. Emojis are matched by ID and compared field by
    /// field. Empty when there is no old list.
    pub fn changed(&self) -> Vec<(&Arc<Emoji>, &Emoji)> {
        self.old.as_ref().map_or_else(Vec::new, |old| {
            changed(old, &self.new.emojis, |emoji| emoji.id)
        })
    }
}

impl GuildStickersUpdate {
    /// The stickers the guild has now and did not have before (created),
    /// in the order of the new list. Empty when there is no old list.
    pub fn added(&self) -> Vec<&GuildSticker> {
        self.old.as_ref().map_or_else(Vec::new, |old| {
            added(old, &self.new.stickers, |sticker| sticker.id)
        })
    }

    /// The stickers the guild had before and no longer has (deleted), in
    /// the order of the old list (by ID). Empty when there is no old list.
    pub fn removed(&self) -> Vec<&Arc<GuildSticker>> {
        self.old.as_ref().map_or_else(Vec::new, |old| {
            removed(old, &self.new.stickers, |sticker| sticker.id)
        })
    }

    /// The stickers in both lists whose data differs (renamed, new
    /// description or tags, availability changed), as `(old, new)` pairs
    /// in the order of the new list. Stickers are matched by ID and
    /// compared field by field. Empty when there is no old list.
    pub fn changed(&self) -> Vec<(&Arc<GuildSticker>, &GuildSticker)> {
        self.old.as_ref().map_or_else(Vec::new, |old| {
            changed(old, &self.new.stickers, |sticker| sticker.id)
        })
    }
}

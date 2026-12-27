//! A map that the versions of a guild's structure share.

use std::hash::Hash;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use hashbrown::HashMap;

/// A map that costs one reference count to clone. It is copied when a clone
/// is changed while others still have it, so that an event about a role
/// does not copy the channels and emojis too.
///
/// Any use through `&mut` is a change.
pub(crate) struct SharedMap<K, V>(Arc<HashMap<K, V>>);

impl<K, V> Clone for SharedMap<K, V> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K, V> Default for SharedMap<K, V> {
    fn default() -> Self {
        HashMap::default().into()
    }
}

impl<K: std::fmt::Debug, V: std::fmt::Debug> std::fmt::Debug for SharedMap<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl<K, V> Deref for SharedMap<K, V> {
    type Target = HashMap<K, V>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<K: Clone, V: Clone> DerefMut for SharedMap<K, V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl<K, V> From<HashMap<K, V>> for SharedMap<K, V> {
    fn from(map: HashMap<K, V>) -> Self {
        Self(Arc::new(map))
    }
}

impl<K: Eq + Hash, V> FromIterator<(K, V)> for SharedMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        entries.into_iter().collect::<HashMap<K, V>>().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_leaves_the_other_clones_alone() {
        let first: SharedMap<u8, u8> = [(1, 10)].into_iter().collect();
        let mut second = first.clone();
        assert!(Arc::ptr_eq(&first.0, &second.0));
        second.insert(2, 20);
        assert_eq!((first.len(), second.len()), (1, 2));
        assert_eq!(second.get(&1), Some(&10));
    }
}

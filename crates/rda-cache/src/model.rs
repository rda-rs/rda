//! Custom cached models: slim representations of a resource that the cache
//! keeps next to (or instead of) its full model.

use std::any::{Any, TypeId};
use std::sync::Arc;

use rda_model::id::UserId;

use crate::Cache;
use crate::member::CachedMember;
use crate::policy::{MemberFacts, MemberPolicy};
use crate::resource::CacheResource;

/// A type-erased model value, shared by readers.
pub(crate) type ModelValue = Arc<dyn Any + Send + Sync>;

/// A slim model of `T` that the cache keeps instead of the full `T`.
///
/// The full models are built for every purpose at once; a bot that only
/// needs a few fields of each member pays for all of them. A custom model
/// keeps just those fields: register it with
/// [`CachePolicy::member_model`](crate::CachePolicy::member_model), turn
/// the full members off (the default [`MemberPolicy::own`] keeps only the
/// bot's own membership, which permission checks need), and read the
/// models with [`GuildCache::member_model`](crate::GuildCache::member_model).
///
/// The cache converts each full value with [`from_full`](Self::from_full)
/// on the guild's writer whenever an event brings it (`GUILD_CREATE`,
/// `GUILD_MEMBER_ADD`, `GUILD_MEMBER_UPDATE`, `GUILD_MEMBERS_CHUNK`, a voice
/// state with member data), and drops the model when the member leaves or
/// the guild goes. The full value is built only for the conversion and
/// dropped afterwards; for members, its user is not added to the cache's
/// global user map, so a model keeps nothing alive but itself.
///
/// For now `T` is [`CachedMember`]: members are by far the most numerous
/// cache entries. Other sources may follow; [`ModelSource`] lists them.
///
/// # Snapshots
///
/// Models are user types the cache cannot serialize, so cache snapshots do
/// not contain them, and a cache with models refuses to restore one
/// (`SnapshotError::CustomModels` with the `snapshot` feature): it would
/// come back without models that no resumed session refills. Such a bot
/// starts with a fresh session, whose `GUILD_CREATE`s fill the models.
///
/// # Examples
///
/// ```
/// use rda_cache::{CacheModel, CachePolicy, CachedMember, MemberPolicy};
/// use rda_model::id::{RoleId, UserId};
///
/// /// The ID and roles of a member: about a fifth of a full member.
/// struct SlimMember {
///     user_id: UserId,
///     roles: Box<[RoleId]>,
/// }
///
/// impl CacheModel<CachedMember> for SlimMember {
///     fn from_full(member: &CachedMember) -> Self {
///         Self {
///             user_id: member.user_id,
///             roles: member.roles.clone(),
///         }
///     }
///
///     fn heap_bytes(&self) -> usize {
///         size_of_val(&*self.roles)
///     }
/// }
///
/// // Full data for the bot's own membership, the slim model for everyone.
/// let policy = CachePolicy::default().member_model::<SlimMember>(MemberPolicy::all());
/// # let _ = policy;
/// ```
pub trait CacheModel<T: ModelSource>: Send + Sync + Sized + 'static {
    /// Builds the model from the full value. It runs on the guild's writer
    /// for every event that brings the value, outside every cache lock;
    /// keep it cheap.
    fn from_full(full: &T) -> Self;

    /// The bytes the model owns on the heap (strings, lists), for the
    /// memory estimate of [`ModelStats`]. The default, 0, fits a model of
    /// plain fields. It is asked once when the model is stored and once
    /// when it is replaced or removed, so it must return the same number
    /// for the same value.
    fn heap_bytes(&self) -> usize {
        0
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for crate::member::CachedMember {}
}

/// A full model that [`CacheModel`]s can be built from. Implemented by the
/// cache for its sources only; for now [`CachedMember`].
pub trait ModelSource: sealed::Sealed + 'static {
    /// The resource the source belongs to.
    const RESOURCE: CacheResource;
}

impl ModelSource for CachedMember {
    const RESOURCE: CacheResource = CacheResource::Members;
}

/// How much of one custom model the cache holds; see
/// [`Cache::model_stats`](crate::Cache::model_stats). With the `memstats`
/// feature, `bytes` estimates its memory.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ModelStats {
    /// The model's Rust type name, as [`std::any::type_name`] gives it.
    pub name: &'static str,
    /// The resource the model is built from.
    pub source: CacheResource,
    /// Models held, over all guilds.
    pub entries: usize,
    /// `size_of` of the model.
    pub(crate) entry_size: usize,
    /// The sum of the held models' [`CacheModel::heap_bytes`].
    pub(crate) heap_bytes: u64,
}

/// A registered member model: how to build and weigh it, and which members
/// get one.
#[derive(Clone)]
pub(crate) struct MemberModel {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) entry_size: usize,
    pub(crate) select: MemberPolicy,
    build: fn(&CachedMember) -> ModelValue,
    heap: fn(&(dyn Any + Send + Sync)) -> usize,
}

impl std::fmt::Debug for MemberModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemberModel")
            .field("name", &self.name)
            .field("select", &self.select)
            .finish_non_exhaustive()
    }
}

impl MemberModel {
    pub(crate) fn new<M: CacheModel<CachedMember>>(select: MemberPolicy) -> Self {
        fn build<M: CacheModel<CachedMember>>(member: &CachedMember) -> ModelValue {
            Arc::new(M::from_full(member))
        }
        fn heap<M: CacheModel<CachedMember>>(value: &(dyn Any + Send + Sync)) -> usize {
            value.downcast_ref::<M>().map_or(0, M::heap_bytes)
        }
        Self {
            type_id: TypeId::of::<M>(),
            name: std::any::type_name::<M>(),
            entry_size: size_of::<M>(),
            select,
            build: build::<M>,
            heap: heap::<M>,
        }
    }

    /// The model of `member`, if the model's member policy selects it.
    pub(crate) fn admit(&self, member: &CachedMember, facts: MemberFacts) -> Option<ModelValue> {
        self.select
            .keeps(member, facts)
            .then(|| (self.build)(member))
    }
}

/// One model's values in one guild.
pub(crate) struct ModelMap {
    type_id: TypeId,
    entries: hashbrown::HashMap<UserId, ModelValue>,
    heap: u64,
}

impl std::fmt::Debug for ModelMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelMap")
            .field("entries", &self.entries.len())
            .field("heap", &self.heap)
            .finish()
    }
}

impl ModelMap {
    /// Empty maps for `models`, in their order.
    pub(crate) fn for_models(models: &[MemberModel]) -> Vec<Self> {
        models
            .iter()
            .map(|model| Self {
                type_id: model.type_id,
                entries: hashbrown::HashMap::new(),
                heap: 0,
            })
            .collect()
    }

    /// Stores `value` as member `user`'s model, or removes it for `None`.
    pub(crate) fn set(&mut self, model: &MemberModel, user: UserId, value: Option<ModelValue>) {
        let old = match value {
            Some(value) => {
                self.heap += (model.heap)(&*value) as u64;
                self.entries.insert(user, value)
            }
            None => self.entries.remove(&user),
        };
        if let Some(old) = old {
            self.heap = self.heap.saturating_sub((model.heap)(&*old) as u64);
        }
    }

    pub(crate) fn contains(&self, user: UserId) -> bool {
        self.entries.contains_key(&user)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn heap(&self) -> u64 {
        self.heap
    }
}

/// The model `M` of member `user` in `maps`.
pub(crate) fn find<M: Any + Send + Sync>(maps: &[ModelMap], user: UserId) -> Option<Arc<M>> {
    let map = maps.iter().find(|map| map.type_id == TypeId::of::<M>())?;
    map.entries.get(&user)?.clone().downcast::<M>().ok()
}

/// Every model `M` in `maps`.
pub(crate) fn all<M: Any + Send + Sync>(maps: &[ModelMap]) -> Vec<Arc<M>> {
    maps.iter()
        .find(|map| map.type_id == TypeId::of::<M>())
        .map(|map| {
            map.entries
                .values()
                .filter_map(|value| value.clone().downcast::<M>().ok())
                .collect()
        })
        .unwrap_or_default()
}

impl Cache {
    /// The custom model `M` of member `user` in guild `guild`, if the cache
    /// keeps one: shorthand for
    /// [`guild`](Self::guild)`(guild)?.`[`member_model`](crate::GuildCache::member_model)`(user)`.
    pub fn member_model<M: CacheModel<CachedMember>>(
        &self,
        guild: rda_model::id::GuildId,
        user: UserId,
    ) -> Option<Arc<M>> {
        self.guild(guild)?.member_model(user)
    }

    /// How much of each registered custom model the cache holds, in the
    /// order they were registered. It visits every guild; call it for
    /// metrics, not on a hot path. With the `memstats` feature,
    /// `ModelStats::bytes` estimates their memory.
    pub fn model_stats(&self) -> Vec<ModelStats> {
        let mut stats: Vec<ModelStats> = self
            .policy
            .member_models
            .iter()
            .map(|model| ModelStats {
                name: model.name,
                source: CacheResource::Members,
                entries: 0,
                entry_size: model.entry_size,
                heap_bytes: 0,
            })
            .collect();
        for (_, cache) in self.guilds.pin().iter() {
            for (stats, map) in stats.iter_mut().zip(cache.models.read().iter()) {
                stats.entries += map.len();
                stats.heap_bytes += map.heap();
            }
        }
        stats
    }
}

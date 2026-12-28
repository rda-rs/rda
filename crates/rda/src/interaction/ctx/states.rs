//! The shared values of a bot.

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use rda_base::rt::{MaybeSend, MaybeSync};

use crate::error::{Error, Result};
use crate::sync::SharedAny;

/// Shared values provided with [`Router::state`](crate::interaction::router::Router::state),
/// one per type. Each is stored as an `Arc<T>`, so a lookup clones the
/// `Arc` out of a borrow (an `Arc<dyn Any>` without `Send + Sync`, as on
/// wasm32, cannot be downcast directly).
#[derive(Clone, Default)]
pub(crate) struct States(Arc<HashMap<TypeId, Arc<SharedAny>>>);

impl States {
    /// Adds `value`, replacing an earlier value of the same type.
    pub(crate) fn insert<T: MaybeSend + MaybeSync + 'static>(&mut self, value: T) {
        Arc::make_mut(&mut self.0).insert(TypeId::of::<T>(), Arc::new(Arc::new(value)));
    }

    /// Changes the value of type `T`, made with `T::default()` when there is
    /// none; `false` when it is in use already.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn update<T: Default + Send + Sync + 'static>(
        &mut self,
        change: impl FnOnce(&mut T),
    ) -> bool {
        let value = Arc::make_mut(&mut self.0)
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(Arc::new(T::default())));
        let value = Arc::get_mut(value)
            .and_then(|value| value.downcast_mut::<Arc<T>>())
            .and_then(Arc::get_mut);
        let Some(value) = value else { return false };
        change(value);
        true
    }

    /// Whether there is a value of the type `id`.
    #[cfg_attr(
        not(any(
            all(feature = "gateway", not(target_arch = "wasm32")),
            feature = "http-mode"
        )),
        allow(dead_code)
    )]
    pub(crate) fn contains(&self, id: TypeId) -> bool {
        self.0.contains_key(&id)
    }

    /// What to do about the type `id`, called `name`, that has no value.
    #[cfg_attr(not(feature = "cache"), allow(unused_variables))]
    pub(crate) fn missing(id: TypeId, name: &str) -> String {
        #[cfg(feature = "cache")]
        if id == TypeId::of::<rda_cache::Cache>() {
            return "the cache is shared as `Arc<Cache>`: take an `Arc<Cache>` parameter, or \
                    use `ctx.cache()`, instead of `State<Cache>`"
                .to_owned();
        }
        format!(
            "no state of type `{name}` was provided; add it with `.state(..)` on the client \
             builder (or the router)"
        )
    }

    /// The value of type `T`.
    pub(crate) fn get<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
        let value = self.0.get(&TypeId::of::<T>()).ok_or_else(|| {
            Error::not_provided(Self::missing(TypeId::of::<T>(), type_name::<T>()))
        })?;
        let value = value
            .downcast_ref::<Arc<T>>()
            .cloned()
            .ok_or_else(|| Error::internal("state map holds a value of the wrong type"))?;
        Ok(State(value))
    }

    /// The value of type `T`, borrowed.
    pub(crate) fn peek<T: MaybeSend + MaybeSync + 'static>(&self) -> Option<&T> {
        let value = self.0.get(&TypeId::of::<T>())?;
        value.downcast_ref::<Arc<T>>().map(|value| &**value)
    }
}

impl fmt::Debug for States {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("States")
            .field("count", &self.0.len())
            .finish()
    }
}

/// A shared value provided with
/// [`Router::state`](crate::interaction::router::Router::state), as a command
/// parameter or from [`Ctx::state`].
///
/// It derefs to the value, which is shared (an `Arc` inside), so cloning a
/// `State` is cheap and the value does not have to be `Clone`. For a value
/// that changes, put the synchronization inside it (an atomic, a mutex or a
/// database pool).
///
/// The field is public so a parameter can destructure it:
/// `State(db): State<Db>` gives the `Arc<Db>`.
pub struct State<T: ?Sized>(pub Arc<T>);

impl<T: ?Sized> State<T> {
    /// The shared value itself.
    pub fn into_inner(self) -> Arc<T> {
        self.0
    }
}

impl<T: ?Sized> Clone for State<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: ?Sized> Deref for State<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for State<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

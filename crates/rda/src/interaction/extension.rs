//! Values that belong to one use: [`Extension`].

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::rt::{MaybeSend, MaybeSync};

use super::ctx::{Ctx, Extract, HybridExtract};
use crate::error::{Error, Result};
use crate::sync::SharedAny;

/// The values stored for one use, one per type.
#[derive(Default)]
pub(crate) struct Extensions(Mutex<HashMap<TypeId, Arc<SharedAny>>>);

impl fmt::Debug for Extensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let values = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Extensions")
            .field("count", &values.len())
            .finish()
    }
}

/// A value stored for this one use with [`Ctx::insert_extension`], as a
/// parameter or from [`Ctx::extension`].
///
/// A middleware or a check often reads something the command needs too: the
/// user's account from the database, the server's settings, the time the use
/// began. Storing it saves reading it again. Unlike a
/// [`State`](super::ctx::State), which the whole bot shares, it belongs to
/// one use of one command, one click or one form, and goes away with it.
///
/// A handler that takes `Extension<T>` fails with an internal error when
/// nothing stored a `T`; take `Option<Extension<T>>` where that is fine. It
/// works in slash and prefix commands, and in component and modal handlers.
///
/// It derefs to the value. The field is public, so a parameter can take it
/// apart: `Extension(account): Extension<Account>` gives an `Arc<Account>`.
///
/// # Examples
///
/// ```
/// use rda::interaction::ctx::Extension;
/// use rda::middleware::{Next, point};
/// use rda::prelude::*;
///
/// struct Account {
///     coins: u64,
/// }
///
/// # async fn load_account(_user: UserId) -> Result<Account> { Ok(Account { coins: 5 }) }
/// /// Reads the account once and refuses users without coins.
/// async fn with_account(ctx: Ctx, next: Next<point::Command>) -> Result {
///     let account = load_account(ctx.user_id()).await?;
///     if account.coins == 0 {
///         return Err(rda::Error::user("You have no coins left."));
///     }
///     ctx.insert_extension(account);
///     next.run(ctx).await
/// }
///
/// /// Shows your coins
/// #[command(prefix, middleware = with_account)]
/// async fn coins(ctx: Ctx, account: Extension<Account>) -> Result {
///     ctx.reply(format!("You have {} coins.", account.coins)).await?;
///     Ok(())
/// }
/// # let _ = coins;
/// ```
pub struct Extension<T: ?Sized>(pub Arc<T>);

impl<T: ?Sized> Extension<T> {
    /// The shared value itself.
    pub fn into_inner(self) -> Arc<T> {
        self.0
    }
}

impl<T: ?Sized> Clone for Extension<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: ?Sized> Deref for Extension<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Extension<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl<T: MaybeSend + MaybeSync + 'static> Extract for Extension<T> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        ctx.extension()
    }
}

impl<T: MaybeSend + MaybeSync + 'static> HybridExtract for Extension<T> {}

impl Ctx {
    /// Stores `value` for the rest of this use, so that what runs later (a
    /// middleware, a check, the handler) can read it with
    /// [`extension`](Self::extension) or an [`Extension<T>`] parameter.
    ///
    /// There is one value per type: another one replaces the first, so give
    /// each value a type of its own instead of storing a bare `String` or
    /// `u64`. Every clone of this context, and the component or modal
    /// context made of it, reads the same values. The next use starts
    /// without any, also a click on a message this one sent and a command
    /// that runs again after an edit.
    pub fn insert_extension<T: MaybeSend + MaybeSync + 'static>(&self, value: T) {
        let mut values = self
            .extensions()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Stored as an `Arc<T>`, like the shared values: `State` explains
        // why.
        values.insert(TypeId::of::<T>(), Arc::new(Arc::new(value)));
    }

    /// The value of type `T` stored for this use with
    /// [`insert_extension`](Self::insert_extension). Prefer an
    /// [`Extension<T>`] parameter; this is for middleware, checks and
    /// helpers.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when nothing stored a `T`. Use `.ok()` where
    /// the value may be missing.
    pub fn extension<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<Extension<T>> {
        let values = self
            .extensions()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        values
            .get(&TypeId::of::<T>())
            .and_then(|value| value.downcast_ref::<Arc<T>>())
            .map(|value| Extension(Arc::clone(value)))
            .ok_or_else(|| {
                Error::not_provided(format!(
                    "nothing stored a `{}` for this use; store it with `Ctx::insert_extension` \
                     in a middleware or check that runs before",
                    type_name::<T>()
                ))
            })
    }
}

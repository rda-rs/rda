//! The scopes and plugins a route belongs to.

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use std::any::TypeId;
use std::sync::PoisonError;

use rda_model::interaction::InteractionType;

use super::super::IncomingInteraction;
use super::super::scope::Scope;
use super::{Catalog, ListedPlugin, PluginScope, Route, RouteOrigin, Router};
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use crate::middleware::Chain;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use crate::middleware::point;
use crate::setup::Owner;

impl Router {
    /// Registers the routes `routes` adds inside `scope`: its error
    /// handler and middleware apply to those commands, components and
    /// modals only, inside the router's own (see [`scope`](crate::interaction::scope)
    /// for the order). This is what a plugin's registrations go through;
    /// use it directly for a bare router.
    ///
    /// Scopes nest: routes added in a `scoped` call inside another
    /// belong to both, the inner one closer to the handler. Middleware
    /// added with [`middleware`](Self::middleware) inside `routes` are
    /// global as usual; put scoped ones in `scope`.
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use rda::interaction::IncomingInteraction;
    /// use rda::interaction::router::{ErrorCtx, Router};
    /// use rda::interaction::scope::Scope;
    /// use rda::time::RealClock;
    ///
    /// async fn export(_: IncomingInteraction) -> rda::Result {
    ///     Err(rda::Error::internal("the export service is down"))
    /// }
    ///
    /// let reports = Scope::new().on_error(async |ctx: ErrorCtx| {
    ///     // Handles the errors of the commands inside the scope only.
    ///     ctx.reply_default().await;
    ///     Ok(())
    /// });
    /// let router = Router::new(Arc::new(RealClock::new()))
    ///     .scoped(reports, |router| router.command("export", export));
    /// # let _ = router;
    /// ```
    pub fn scoped(mut self, scope: Scope, routes: impl FnOnce(Self) -> Self) -> Self {
        let (outer, index) = self.open_scope();
        *self.plugin_scope_mut(index) = scope;
        let mut router = routes(self);
        router.close_scope(outer);
        router
    }

    /// Makes `scope` the one new routes belong to; returns the one before.
    #[cfg_attr(
        not(any(
            feature = "flows",
            all(feature = "gateway", not(target_arch = "wasm32"))
        )),
        allow(dead_code)
    )]
    pub(crate) fn enter_scope(&mut self, scope: Option<usize>) -> Option<usize> {
        std::mem::replace(&mut self.current_scope, scope)
    }

    /// Who registers now.
    pub(crate) fn owner(&self) -> Owner {
        self.owner_of(self.current_scope)
    }

    /// The plugin of `scope`, or the bot itself.
    pub(crate) fn owner_of(&self, scope: Option<usize>) -> Owner {
        let catalog = self.states.get::<Catalog>().ok();
        Owner {
            plugin: scope
                .zip(catalog)
                .and_then(|(scope, catalog)| catalog.plugin(scope)),
            scope,
        }
    }

    /// Who registered the commands named `name`.
    pub(crate) fn owners_of(&self, name: &str) -> Vec<Owner> {
        let Ok(catalog) = self.states.get::<Catalog>() else {
            return Vec::new();
        };
        let listed = catalog.listed();
        let named = listed.iter().filter(|listed| listed.spec.name() == name);
        named.map(|listed| self.owner_of(listed.scope)).collect()
    }

    /// `scope` and the plugin scopes around it, the outermost first.
    pub(crate) fn scope_path(&self, scope: Option<usize>) -> Vec<usize> {
        let mut path: Vec<usize> = std::iter::successors(scope, |index| {
            self.plugin_scopes
                .get(*index)
                .and_then(|entry| entry.parent)
        })
        .collect();
        path.reverse();
        path
    }

    /// The scopes of the plugins.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn plugin_indexes(&self) -> std::ops::Range<usize> {
        0..self.plugin_scopes.len()
    }

    /// The event middleware of the plugin scopes `path`, in that order.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn plugin_event_chain(&self, path: &[usize]) -> Chain<point::Event> {
        Chain::concat(
            path.iter()
                .filter_map(|index| Some(self.plugin_scopes.get(*index)?.scope.event_chain())),
        )
    }

    /// Whether `inner` is `outer` or inside it; the bot itself is around
    /// every plugin.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn encloses(&self, outer: Option<usize>, inner: Option<usize>) -> bool {
        outer.is_none_or(|outer| self.scope_path(inner).contains(&outer))
    }

    /// Changes the shared value of type `T`, made with `T::default()` when
    /// there is none; `false` when a handler holds it already.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn update_state<T: Default + Send + Sync + 'static>(
        &mut self,
        change: impl FnOnce(&mut T),
    ) -> bool {
        self.states.update(change)
    }

    /// Opens a new, empty plugin scope inside the current one and makes
    /// it current. Returns the scope that was current before, to restore
    /// with [`close_scope`](Self::close_scope), and the new scope's index.
    pub(crate) fn open_scope(&mut self) -> (Option<usize>, usize) {
        let outer = self.current_scope;
        self.plugin_scopes.push(PluginScope {
            scope: Scope::new(),
            parent: outer,
        });
        if let Ok(catalog) = self.states.get::<Catalog>() {
            let mut plugins = catalog
                .plugins
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            plugins.push(ListedPlugin {
                name: None,
                #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
                type_id: None,
                parent: outer,
                toggle: None,
            });
        }
        let index = self.plugin_scopes.len() - 1;
        self.current_scope = Some(index);
        (outer, index)
    }

    /// Makes `outer` (from [`open_scope`](Self::open_scope)) current
    /// again.
    pub(crate) fn close_scope(&mut self, outer: Option<usize>) {
        self.current_scope = outer;
    }

    /// Names the plugin of scope `index`, for lists of the commands.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn name_plugin(&self, index: usize, name: &'static str, type_id: TypeId) {
        if let Ok(catalog) = self.states.get::<Catalog>() {
            catalog.change_plugin(index, |plugin| {
                plugin.name = Some(name);
                plugin.type_id = Some(type_id);
            });
        }
    }

    /// Notes that servers can switch off the plugin of scope `index`, and
    /// whether it is on in those that never did.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn note_toggle(&self, index: usize, default: bool) {
        if let Ok(catalog) = self.states.get::<Catalog>() {
            catalog.change_plugin(index, |plugin| plugin.toggle = Some(default));
        }
    }

    /// The names of the plugins that servers can switch off.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn toggleable_plugins(&self) -> Vec<&'static str> {
        let Ok(catalog) = self.states.get::<Catalog>() else {
            return Vec::new();
        };
        let plugins = catalog
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        plugins
            .iter()
            .filter(|plugin| plugin.toggle.is_some())
            .filter_map(|plugin| plugin.name)
            .collect()
    }

    /// The plugin scope `index`, to add to while its plugin sets up.
    pub(crate) fn plugin_scope_mut(&mut self, index: usize) -> &mut Scope {
        &mut self.plugin_scopes[index].scope
    }

    /// The plugin scope `route` belongs to for `interaction`: the one it was
    /// registered in, or for the shared route of the flows that of the
    /// flow.
    fn plugin_of(&self, route: &Route, interaction: &IncomingInteraction) -> Option<usize> {
        #[cfg(feature = "flows")]
        if let Some((_, scope)) = crate::flow::route_of(&self.states, &interaction.core) {
            return scope;
        }
        let _ = interaction;
        route.plugin
    }

    /// Where `interaction` goes, for what its handler opens.
    pub(super) fn origin(
        &self,
        route: &Route,
        interaction: &IncomingInteraction,
        label: &str,
        scopes: Vec<Scope>,
    ) -> RouteOrigin {
        let core = &interaction.core;
        let label = match core.kind {
            #[cfg(feature = "flows")]
            _ if crate::flow::route_of(&self.states, core).is_some() => {
                let name = crate::flow::route_of(&self.states, core).map_or("", |(name, _)| name);
                format!("flow/{name}")
            }
            InteractionType::MessageComponent => format!("component/{label}"),
            InteractionType::ModalSubmit => format!("modal/{label}"),
            _ => label.to_owned(),
        };
        RouteOrigin {
            label,
            scopes,
            plugin: self.plugin_of(route, interaction),
            ephemeral: interaction.responder.is_ephemeral_by_default(),
        }
    }

    /// The non-empty scopes `route` belongs to for `interaction`,
    /// outermost first: its plugins', then its command's.
    pub(super) fn scopes_of(&self, route: &Route, interaction: &IncomingInteraction) -> Vec<Scope> {
        let mut scopes = self.plugin_scopes_of(self.plugin_of(route, interaction));
        if let Some(own) = &route.scopes {
            scopes.extend(own(interaction));
        }
        scopes.retain(|scope| !scope.is_empty());
        scopes
    }

    /// The scopes of plugin scope `plugin` and the ones around it,
    /// outermost first.
    fn plugin_scopes_of(&self, plugin: Option<usize>) -> Vec<Scope> {
        self.scope_path(plugin)
            .into_iter()
            .filter_map(|index| Some(self.plugin_scopes.get(index)?.scope.clone()))
            .collect()
    }

    /// The non-empty scopes of the prefix command `route`, outermost
    /// first: its plugins', then its command's, as for its slash uses.
    pub(crate) fn prefix_scopes(
        &self,
        route: &crate::interaction::prefix::PrefixRoute,
    ) -> Vec<Scope> {
        let mut scopes = self.plugin_scopes_of(route.plugin);
        scopes.push(route.scope.clone());
        scopes.retain(|scope| !scope.is_empty());
        scopes
    }
}

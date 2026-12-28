//! Lobbies of the Discord Social SDK: [`create_lobby`] and
//! [`LobbyIdExt`].

use std::collections::BTreeMap;
use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    BulkUpdateLobbyMemberRequest, CreateLobbyRequest, LobbyMemberRequest, UpdateLobbyRequest,
};
use rda_http::client::Http;
use rda_model::id::{LobbyId, UserId};
use rda_model::lobby::{Lobby, LobbyMember};
use rda_model::str::Str;

use super::{AsHttp, whole_seconds};
use crate::error::{Error, Result};

// discord: developers/resources/lobby.mdx, "Create Lobby" and "Bulk Update
// Lobby Members": 25 members per request, an idle timeout of 5 to 604800
// seconds, metadata of at most 1000 characters in total.
const MEMBERS_MAX: usize = 25;
const IDLE_MIN: Duration = Duration::from_secs(5);
const IDLE_MAX: Duration = Duration::from_secs(604_800);
const METADATA_MAX: usize = 1000;

/// Creates a lobby: a group of players of your game who can chat and talk
/// through the Discord Social SDK. Set its members, metadata and timeout on
/// the returned [`SaveLobby`], then await it for the lobby.
///
/// Players cannot join or leave such a lobby themselves; your server adds
/// and removes them with [`LobbyIdExt`].
///
/// Low-level equivalent: [`Api::create_lobby`](rda_http::client::Api::create_lobby).
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda::prelude::Http, sam: rda::model::id::UserId) -> rda::Result {
/// use rda::ext::{LobbyIdExt as _, create_lobby};
///
/// let lobby = create_lobby(&http).member(sam).metadata("map", "desert").await?;
/// lobby.id.delete_lobby(&http).await?;
/// # Ok(()) }
/// ```
// discord: developers/resources/lobby.mdx, "Create Lobby".
pub fn create_lobby(via: &impl AsHttp) -> SaveLobby {
    SaveLobby::new(via.as_http().clone(), None)
}

/// A new lobby from [`create_lobby`], or a change to one from
/// [`LobbyIdExt::edit_lobby`]; await it for the lobby as it is then.
#[must_use = "nothing is saved until it is awaited"]
pub struct SaveLobby {
    http: Http,
    lobby: Option<LobbyId>,
    members: Option<Vec<LobbyMemberRequest>>,
    metadata: Option<BTreeMap<Str, Str>>,
    idle_timeout: Option<Duration>,
}

impl SaveLobby {
    fn new(http: Http, lobby: Option<LobbyId>) -> Self {
        Self {
            http,
            lobby,
            members: None,
            metadata: None,
            idle_timeout: None,
        }
    }

    /// Puts a user into the lobby, up to 25 of them. When editing, the
    /// members named replace all earlier ones; use
    /// [`update_lobby_members`](LobbyIdExt::update_lobby_members) to change
    /// single ones.
    pub fn member(self, user: impl Into<UserId>) -> Self {
        self.member_with(LobbyMemberRequest::new(user.into()))
    }

    /// Like [`member`](Self::member), with metadata, flags or a name.
    pub fn member_with(mut self, member: LobbyMemberRequest) -> Self {
        self.members.get_or_insert_default().push(member);
        self
    }

    /// Sets a value of the lobby's metadata, which your game can read. All
    /// keys and values together have up to 1000 characters. When editing,
    /// the values named replace all earlier ones.
    pub fn metadata(mut self, key: impl Into<Str>, value: impl Into<Str>) -> Self {
        self.metadata
            .get_or_insert_default()
            .insert(key.into(), value.into());
        self
    }

    /// How long the lobby stays when nobody uses it, 5 seconds to 7 days.
    pub fn idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = Some(timeout);
        self
    }

    fn check(&self) -> Result {
        if self
            .members
            .as_ref()
            .is_some_and(|members| members.len() > MEMBERS_MAX)
        {
            return Err(Error::user(
                "A lobby is saved with at most 25 members; add the others afterwards.",
            ));
        }
        if let Some(metadata) = &self.metadata {
            let length = |text: &Str| text.chars().count();
            let total: usize = metadata.iter().map(|(k, v)| length(k) + length(v)).sum();
            if total > METADATA_MAX {
                return Err(Error::user(
                    "A lobby's metadata has at most 1000 characters in total; shorten it.",
                ));
            }
        }
        if self
            .idle_timeout
            .is_some_and(|timeout| !(IDLE_MIN..=IDLE_MAX).contains(&timeout))
        {
            return Err(Error::user(
                "A lobby's idle timeout is 5 seconds to 7 days; choose another one.",
            ));
        }
        Ok(())
    }
}

impl fmt::Debug for SaveLobby {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveLobby")
            .field("lobby", &self.lobby)
            .field("members", &self.members)
            .field("metadata", &self.metadata)
            .field("idle_timeout", &self.idle_timeout)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SaveLobby {
    type Output = Result<Lobby>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Saves the lobby.
    ///
    /// # Errors
    ///
    /// A user error for more than 25 members, more than 1000 characters of
    /// metadata or a timeout outside 5 seconds to 7 days; otherwise when
    /// Discord rejects it.
    // discord: developers/resources/lobby.mdx, "Create Lobby" and "Modify
    // Lobby".
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.check()?;
            let idle = self.idle_timeout.map(whole_seconds);
            macro_rules! fill {
                ($body:expr) => {{
                    let mut body = $body;
                    if let Some(members) = self.members {
                        body = body.members(members);
                    }
                    if let Some(metadata) = self.metadata {
                        body = body.metadata(metadata);
                    }
                    if let Some(idle) = idle {
                        body = body.idle_timeout_seconds(idle);
                    }
                    body
                }};
            }
            let api = self.http.api();
            Ok(match self.lobby {
                None => api.create_lobby(fill!(CreateLobbyRequest::new())).await?,
                Some(lobby) => {
                    api.update_lobby(lobby, fill!(UpdateLobbyRequest::new()))
                        .idempotent()
                        .await?
                }
            })
        })
    }
}

/// Methods on [`LobbyId`]. The bot can use them only for lobbies of its own
/// application.
///
/// Only RDA implements this trait.
pub trait LobbyIdExt: crate::sealed::Sealed {
    /// Fetches the lobby with its members.
    ///
    /// Low-level equivalent: [`Api::get_lobby`](rda_http::client::Api::get_lobby).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the lobby is
    /// gone.
    // discord: developers/resources/lobby.mdx, "Get Lobby".
    fn fetch_lobby(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Lobby>>;

    /// Changes the lobby's members, metadata or timeout. Set what changes
    /// on the returned [`SaveLobby`], then await it.
    ///
    /// Low-level equivalent: [`Api::update_lobby`](rda_http::client::Api::update_lobby).
    // discord: developers/resources/lobby.mdx, "Modify Lobby".
    fn edit_lobby(self, via: &impl AsHttp) -> SaveLobby;

    /// Deletes the lobby. Deleting one that is gone is no error.
    ///
    /// Low-level equivalent: [`Api::delete_lobby`](rda_http::client::Api::delete_lobby).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/lobby.mdx, "Delete Lobby".
    fn delete_lobby(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Adds, changes and removes members, in requests of 25; one is removed
    /// when its request says [`remove_member(true)`](BulkUpdateLobbyMemberRequest::remove_member).
    /// Returns the members added or changed. Discord leaves out those it
    /// did not accept, for example because they are in too many lobbies.
    ///
    /// Low-level equivalent: [`Api::bulk_update_lobby_members`](rda_http::client::Api::bulk_update_lobby_members).
    ///
    /// # Errors
    ///
    /// When Discord rejects a request; the ones before it stay done.
    // discord: developers/resources/lobby.mdx, "Bulk Update Lobby Members".
    fn update_lobby_members(
        self,
        via: &impl AsHttp,
        members: impl IntoIterator<Item = BulkUpdateLobbyMemberRequest>,
    ) -> BoxFuture<'static, Result<Vec<LobbyMember>>>;

    /// Adds a user to the lobby.
    ///
    /// Low-level equivalent: [`Api::add_lobby_member`](rda_http::client::Api::add_lobby_member).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the lobby is
    /// full.
    // discord: developers/resources/lobby.mdx, "Add a Member to a Lobby".
    fn add_lobby_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result<LobbyMember>>;

    /// Removes a user from the lobby. Removing one who is not in it is no
    /// error.
    ///
    /// Low-level equivalent: [`Api::delete_lobby_member`](rda_http::client::Api::delete_lobby_member).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the lobby is
    /// gone.
    // discord: developers/resources/lobby.mdx, "Remove a Member from a Lobby".
    fn remove_lobby_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result>;
}

impl LobbyIdExt for LobbyId {
    fn fetch_lobby(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Lobby>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_lobby(self).await?) })
    }

    fn edit_lobby(self, via: &impl AsHttp) -> SaveLobby {
        SaveLobby::new(via.as_http().clone(), Some(self))
    }

    fn delete_lobby(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().delete_lobby(self).await?) })
    }

    fn update_lobby_members(
        self,
        via: &impl AsHttp,
        members: impl IntoIterator<Item = BulkUpdateLobbyMemberRequest>,
    ) -> BoxFuture<'static, Result<Vec<LobbyMember>>> {
        let http = via.as_http().clone();
        let mut members: Vec<_> = members.into_iter().collect();
        Box::pin(async move {
            let mut saved = Vec::new();
            while !members.is_empty() {
                let rest = members.split_off(members.len().min(MEMBERS_MAX));
                let batch = std::mem::replace(&mut members, rest);
                saved.extend(http.api().bulk_update_lobby_members(self, batch).await?);
            }
            Ok(saved)
        })
    }

    fn add_lobby_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result<LobbyMember>> {
        let user = user.into();
        let http = via.as_http().clone();
        Box::pin(async move {
            let body = rda_http::api::AddLobbyMemberRequest::new();
            Ok(http.api().add_lobby_member(self, user, body).await?)
        })
    }

    fn remove_lobby_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result> {
        let user = user.into();
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().delete_lobby_member(self, user).await?) })
    }
}

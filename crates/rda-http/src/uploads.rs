//! The endpoints that take a file in a form instead of a JSON body.
//!
//! Most uploads travel with a message ([`Request::files`]) or inside JSON
//! (emoji images). Three endpoints read a `multipart/form-data` form, which
//! is outside what the endpoint generator emits, so they are written here:
//!
//! - [`Api::create_guild_sticker`], with [`CreateGuildStickerRequest`]
//! - [`Api::update_invite_target_users`]
//! - [`Api::upload_application_attachment`]
//!
//! These are the raw endpoints: Discord checks the values. The `rda` crate's
//! `GuildIdExt::create_sticker` checks a sticker before sending it.

use std::fmt::Write as _;

use rda_model::application::ActivitiesAttachment;
use rda_model::guild::GuildSticker;
use rda_model::id::{ApplicationId, GuildId, UserId};

use crate::builders::upload::{USER_ID_CSV_HEADER, Upload, form};
use crate::client::Api;
use crate::request::{Request, join, segment};
use crate::route::{Major, Method, Route, RouteKind};

/// The form of [`Api::create_guild_sticker`]: a new sticker's name, tags,
/// description and image file.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct CreateGuildStickerRequest {
    name: String,
    tags: String,
    description: String,
    file: Upload,
}

impl CreateGuildStickerRequest {
    /// A sticker called `name` (2 to 30 characters) made from `file`: a
    /// PNG, APNG, GIF or Lottie JSON file of at most 512 KiB, 320x320
    /// pixels and, if animated, 5 seconds.
    ///
    /// `tags` (1 to 200 characters) is what Discord's clients suggest the
    /// sticker for: they expect the name of a Unicode emoji, such as
    /// `wave`.
    pub fn new(name: impl Into<String>, tags: impl Into<String>, file: Upload) -> Self {
        Self {
            name: name.into(),
            tags: tags.into(),
            description: String::new(),
            file,
        }
    }

    /// Describes the sticker (2 to 100 characters), for screen readers and
    /// the sticker picker. Without it the description is empty.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
}

impl crate::request::FromResponse for ActivitiesAttachment {
    fn from_response(
        route: &crate::route::Route,
        response: crate::client::RawResponse,
    ) -> Result<Self, crate::error::HttpError> {
        crate::request::parse_json(route, response)
    }
}

impl<'a> Api<'a> {
    /// `POST /guilds/{guild_id}/stickers` (`create_guild_sticker`): uploads
    /// a sticker to the guild and returns it.
    ///
    /// Needs the Create Expressions permission and a free sticker slot.
    /// Lottie files are only accepted in verified and partnered guilds.
    /// Supports an audit log [`reason`](Request::reason).
    ///
    /// # Errors
    ///
    /// Awaiting the request fails when Discord rejects it, for example for
    /// a file of the wrong type or size, or a full sticker list.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http, guild: rda_model::id::GuildId, png: Vec<u8>) -> Result<(), rda_http::error::HttpError> {
    /// use rda_http::builders::upload::Upload;
    /// use rda_http::uploads::CreateGuildStickerRequest;
    ///
    /// let form = CreateGuildStickerRequest::new("hello", "wave", Upload::bytes("hello.png", png))
    ///     .description("A waving crab");
    /// let sticker = http.api().create_guild_sticker(guild, form).await?;
    /// # let _ = sticker;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/sticker.mdx, "Create Guild Sticker"
    // (form params; CREATE_GUILD_EXPRESSIONS; X-Audit-Log-Reason)
    pub fn create_guild_sticker(
        self,
        guild_id: GuildId,
        form: CreateGuildStickerRequest,
    ) -> Request<'a, GuildSticker> {
        let fields = [
            ("name", form.name.as_str()),
            ("tags", &form.tags),
            ("description", &form.description),
        ];
        with_form(
            Request::new(
                self.http,
                Route::new(
                    Method::Post,
                    "/guilds/{guild_id}/stickers",
                    Major::Guild(guild_id.get()),
                    RouteKind::Standard,
                    join(&[&"/guilds/", &guild_id.get(), &"/stickers"]),
                ),
            ),
            &fields,
            "file",
            &form.file,
        )
    }

    /// `PUT /invites/{code}/target-users` (`update_invite_target_users`):
    /// makes `users` the only users who can see and accept the invite,
    /// replacing the whole earlier list.
    ///
    /// The list is sent as the CSV file Discord expects. Discord works
    /// through it after answering; follow the progress with
    /// [`get_invite_target_users_job_status`](Api::get_invite_target_users_job_status).
    /// To change only some users, use
    /// [`bulk_add_invite_target_users`](Api::bulk_add_invite_target_users)
    /// and
    /// [`bulk_remove_invite_target_users`](Api::bulk_remove_invite_target_users).
    ///
    /// The bot must have made the invite or have the Manage Server
    /// permission.
    ///
    /// # Errors
    ///
    /// Awaiting the request fails when Discord rejects it, for example for
    /// an unknown invite or IDs that belong to no user.
    // discord: developers/resources/invite.mdx, "Update Target Users" (form
    // param `target_users_file`) and "Get Target Users Job Status"
    pub fn update_invite_target_users(
        self,
        code: &str,
        users: impl IntoIterator<Item = UserId>,
    ) -> Request<'a, ()> {
        let mut csv = USER_ID_CSV_HEADER.to_owned();
        for user in users {
            // Writing to a string cannot fail.
            let _ = writeln!(csv, "{}", user.get());
        }
        with_form(
            Request::new(
                self.http,
                Route::new(
                    Method::Put,
                    "/invites/{code}/target-users",
                    Major::None,
                    RouteKind::Standard,
                    join(&[&"/invites/", &segment(code), &"/target-users"]),
                ),
            ),
            &[],
            "target_users_file",
            &Upload::bytes("target_users.csv", csv),
        )
    }

    /// `POST /applications/{application_id}/attachment`
    /// (`upload_application_attachment`): uploads `file` for the
    /// application's Activity and returns the stored attachment, whose URL
    /// the Activity can show or share.
    ///
    /// Only the file's name and bytes are sent; a description or spoiler
    /// mark on the [`Upload`] is left out.
    ///
    /// # Errors
    ///
    /// Awaiting the request fails when Discord rejects it, for example for
    /// a file that is too large.
    // discord: discord-api-spec openapi.json, `POST
    // /applications/{application_id}/attachment`
    pub fn upload_application_attachment(
        self,
        application_id: ApplicationId,
        file: &Upload,
    ) -> Request<'a, ActivitiesAttachment> {
        with_form(
            Request::new(
                self.http,
                Route::new(
                    Method::Post,
                    "/applications/{application_id}/attachment",
                    Major::None,
                    RouteKind::Standard,
                    join(&[&"/applications/", &application_id.get(), &"/attachment"]),
                ),
            ),
            &[],
            "file",
            file,
        )
    }
}

/// Sets the form as the body, or makes the request fail when awaited if
/// it cannot be encoded.
fn with_form<'a, T>(
    request: Request<'a, T>,
    fields: &[(&str, &str)],
    file_field: &str,
    file: &Upload,
) -> Request<'a, T> {
    match form(fields, file_field, file) {
        Ok(body) => request.body(body),
        Err(error) => request.fail(error.message()),
    }
}

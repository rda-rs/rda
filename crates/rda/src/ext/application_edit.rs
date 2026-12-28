//! The bot's application: [`edit_application`].

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::UpdateApplicationRequest;
use rda_http::client::Http;
use rda_model::application::PrivateApplication;
use rda_model::str::Str;

use super::AsHttp;
use super::image::{NO_LIMIT, image_data};
use crate::error::{Error, Result};

// discord: developers/resources/application.mdx, "Edit Current
// Application": up to 5 tags of at most 20 characters.
const TAGS_MAX: usize = 5;
const TAG_CHARS_MAX: usize = 20;

/// Changes the bot's application, the part of its profile that the
/// Developer Portal shows under "General Information": set the
/// description, tags, icon or install link on the returned
/// [`EditApplication`], then await it.
///
/// The description is the "About Me" of the bot's profile. The bot's name,
/// avatar and banner belong to its user:
/// [`edit_profile`](super::edit_profile).
///
/// Low-level equivalent, which also has the interactions endpoint, webhook
/// events and install settings:
/// [`Api::update_my_application`](rda_http::client::Api::update_my_application).
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// use rda::ext::edit_application;
///
/// edit_application(&ctx)
///     .description("Keeps your server tidy.")
///     .tags(["moderation", "logging"])
///     .await?;
/// # Ok(()) }
/// ```
// discord: developers/resources/application.mdx, "Edit Current Application".
pub fn edit_application(via: &impl AsHttp) -> EditApplication {
    EditApplication {
        http: via.as_http().clone(),
        body: UpdateApplicationRequest::new(),
        tags: None,
        icon: None,
        cover_image: None,
    }
}

/// A change to the bot's application, from [`edit_application`]; await it
/// for the application as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditApplication {
    http: Http,
    body: UpdateApplicationRequest,
    tags: Option<Vec<String>>,
    icon: Option<Vec<u8>>,
    cover_image: Option<Vec<u8>>,
}

impl EditApplication {
    /// Sets the description, shown as "About Me" on the bot's profile. An
    /// empty text removes it.
    pub fn description(mut self, description: impl Into<Str>) -> Self {
        self.body = self.body.description(description);
        self
    }

    /// Replaces the tags that say what the bot does: up to 5 of at most 20
    /// characters each.
    pub fn tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tags = Some(tags.into_iter().map(Into::into).collect());
        self
    }

    /// Sets the application's icon from the bytes of a PNG, JPEG or GIF
    /// file.
    pub fn icon(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.icon = Some(image.into());
        self
    }

    /// Removes the application's icon.
    pub fn clear_icon(mut self) -> Self {
        self.icon = None;
        self.body = self.body.clear_icon();
        self
    }

    /// Sets the default image of rich presence invites from the bytes of a
    /// PNG, JPEG or GIF file.
    pub fn cover_image(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.cover_image = Some(image.into());
        self
    }

    /// Removes the default image of rich presence invites.
    pub fn clear_cover_image(mut self) -> Self {
        self.cover_image = None;
        self.body = self.body.clear_cover_image();
        self
    }

    /// Sets the link behind the "Add App" button of the bot's profile, for
    /// a bot with an install page of its own.
    pub fn custom_install_url(mut self, url: impl Into<Str>) -> Self {
        self.body = self.body.custom_install_url(url);
        self
    }

    /// Sets the page where users link their account for
    /// [linked roles](crate::linked_roles).
    pub fn role_connections_url(mut self, url: impl Into<Str>) -> Self {
        self.body = self.body.role_connections_verification_url(url);
        self
    }
}

impl fmt::Debug for EditApplication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditApplication")
            .field("tags", &self.tags)
            .field("icon", &self.icon.as_ref().map(Vec::len))
            .field("cover_image", &self.cover_image.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditApplication {
    type Output = Result<PrivateApplication>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for more than 5 tags, a tag
    /// that is empty or longer than 20 characters, or an image in an
    /// unknown format; otherwise when Discord rejects it.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = self.body;
            if let Some(tags) = self.tags {
                let fits = |tag: &String| (1..=TAG_CHARS_MAX).contains(&tag.chars().count());
                if tags.len() > TAGS_MAX || !tags.iter().all(fits) {
                    return Err(Error::user(
                        "An application has at most 5 tags of 1 to 20 characters each.",
                    ));
                }
                body = body.tags(tags.into_iter().map(Str::from));
            }
            if let Some(image) = self.icon {
                body = body.icon(image_data(&image, NO_LIMIT, "application icon")?);
            }
            if let Some(image) = self.cover_image {
                body = body.cover_image(image_data(&image, NO_LIMIT, "cover image")?);
            }
            Ok(self
                .http
                .api()
                .update_my_application(body)
                .idempotent()
                .await?)
        })
    }
}

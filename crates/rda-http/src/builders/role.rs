//! Role request bodies: turning [`RoleColors`] into the `colors` of a role
//! create or edit request.
//!
//! [`CreateRoleRequest::colors`](crate::api::CreateRoleRequest::colors)
//! and [`UpdateRoleRequestPartial::colors`](crate::api::UpdateRoleRequestPartial::colors)
//! take the request body [`api::RoleColors`](crate::api::RoleColors),
//! which accepts any numbers. Build the colors with
//! [`RoleColors`] instead, which only holds valid RGB values and the
//! holographic preset, and convert with `.into()`.
//!
//! Gradients and the holographic style need the guild's
//! `ENHANCED_ROLE_COLORS` feature; check with [`RoleColors::allowed_in`]
//! against the guild's features first, since Discord refuses them
//! otherwise.
//!
//! # Examples
//!
//! ```
//! use rda_http::api::UpdateRoleRequestPartial;
//! use rda_model::guild::RoleColors;
//!
//! let body = UpdateRoleRequestPartial::new().colors(RoleColors::gradient(0xFF7A00, 0xC0398A)?.into());
//! # let _ = body;
//! # Ok::<(), rda_model::guild::InvalidRoleColor>(())
//! ```

use rda_model::guild::RoleColors;

impl From<RoleColors> for crate::api::RoleColors {
    /// The request body for `colors`. A color that is not set is left out
    /// of the request (Discord keeps none there).
    fn from(colors: RoleColors) -> Self {
        let mut body = Self::new().primary_color(i64::from(colors.primary()));
        if let Some(secondary) = colors.secondary() {
            body = body.secondary_color(i64::from(secondary));
        }
        if let Some(tertiary) = colors.tertiary() {
            body = body.tertiary_color(i64::from(tertiary));
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_become_the_request_body() {
        let body = crate::api::RoleColors::from(RoleColors::HOLOGRAPHIC);
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"primary_color":11127295,"secondary_color":16759788,"tertiary_color":16761760}"#
        );
        let body = crate::api::RoleColors::from(RoleColors::solid(0x3498DB).unwrap());
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"primary_color":3447003}"#
        );
    }
}

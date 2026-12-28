//! Message components: buttons, select menus, text inputs and layout
//! components.
//!
//! The types here are generated from Discord's OpenAPI schema.

mod interactive;

pub use crate::generated::component::*;
pub use interactive::InteractiveComponent;

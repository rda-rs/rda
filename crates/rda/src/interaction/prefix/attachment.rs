//! Prefix parameters that take a file of the invoking message.

use std::sync::atomic::Ordering;

use rda_base::rt::BoxFuture;
use rda_model::message::Attachment;
use rda_model::utils::args::Args;

use super::param::PrefixParam;
use crate::error::{Error, Result};
use crate::interaction::ctx::Ctx;
use crate::texts::{self, Value};

/// Marks parameters that take a file ([`Attachment`]).
pub struct AttachmentMarker;

/// The next file of the invoking message no parameter has taken yet.
fn next(ctx: &Ctx) -> Option<Attachment> {
    let source = ctx.message_source()?;
    let index = source.files_taken.load(Ordering::Relaxed);
    let file = source.message.attachments.get(index)?.clone();
    source.files_taken.store(index + 1, Ordering::Relaxed);
    Some(file.into())
}

impl PrefixParam<AttachmentMarker> for Attachment {
    const USAGE_HINT: Option<&'static str> = Some("file");

    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        let number = args.arguments_read() + 1;
        Box::pin(async move {
            next(ctx).ok_or_else(|| {
                Error::user_text_with(
                    texts::ARGUMENT_MISSING,
                    &format!("Argument {number}: missing an attached file."),
                    vec![
                        ("number", super::param::argument_number(number)),
                        ("expected", Value::Text("an attached file".to_owned())),
                    ],
                )
            })
        })
    }
}

impl PrefixParam<AttachmentMarker> for Option<Attachment> {
    const USAGE_HINT: Option<&'static str> = Some("file");

    fn prefix_read<'a>(ctx: &'a Ctx, _: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        Box::pin(async move { Ok(next(ctx)) })
    }
}

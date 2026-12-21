# Invalid message

Code: `invalid-message` · `ErrorKind::InvalidMessage` · the user sees the generic message

## What happens

A message, embed or modal broke one of Discord's limits, and RDA refused
to send it: too many characters in the content or an embed field, too
many embeds, buttons or select options, an empty message, a custom ID that
is too long. The error names the field and the limit.

## What to do

Text from users or data (names, descriptions, lists) can grow past the
limits: shorten it before sending, or split long lists into pages (see
[Confirmations and pages](../components-and-modals.md#confirmations-and-pages)).
The builders' API documentation lists the limits.

## Seen as

The handler's log line: `error_code=invalid-message` and a `docs` link to this page.

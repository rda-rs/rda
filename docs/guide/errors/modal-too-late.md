# Modal requested too late

Code: `modal-too-late` · `ErrorKind::ModalTooLate { elapsed }` · the user sees the generic message

## What happens

A handler tried to open a modal after the interaction was already
deferred or answered. Discord allows a modal only as the first answer.
`elapsed` says how long after the interaction arrived.

## What to do

Open the modal before anything else in the handler: no defer and no reply
before it. If something must be looked up first, keep it well under 3
seconds, or show a button that opens the modal. See
[Modals](../components-and-modals.md#modals).

## Seen as

The handler's log line: `error_code=modal-too-late` and a `docs` link to this page.

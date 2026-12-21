# Needs an interaction

Code: `needs-interaction` · `ErrorKind::NeedsInteraction` · the user is asked to use the slash command

## What happens

A hybrid command was used from a message (as a prefix command) and asked
for something only an interaction has: opening a modal or a View, waiting
for a component, an ephemeral answer under `EphemeralFallback::Error`, or a
check that needs interaction data (`requires_sku`, `nsfw`).

## What to do

Use the slash command, or make the prefix path work without the
interaction-only part. See [Answering](../prefix-commands.md#answering)
and [Limits](../prefix-commands.md#limits).

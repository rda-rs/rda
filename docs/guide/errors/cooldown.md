# Cooldown

Code: `cooldown` · `ErrorKind::Cooldown { remaining }` · the user is told how long to wait

## What happens

A command was used again before its cooldown ran out; `remaining` holds
the time left. RDA logs it at DEBUG only.

## What to do

Nothing, unless the cooldown is wrong for the command; see
[Checks and cooldowns](../commands.md#checks-and-cooldowns). The message
is translatable; see [RDA's own texts](../commands.md#rdas-own-texts).

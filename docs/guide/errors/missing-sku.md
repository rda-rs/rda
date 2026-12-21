# Missing SKU

Code: `missing-sku` · `ErrorKind::MissingSku { sku }` · the user gets a premium button

## What happens

A command requires a SKU (`requires_sku`) and the user, or their server
for a guild subscription, has no entitlement to it. The answer carries
Discord's premium button for the SKU, so the user can buy it right there.

## What to do

Nothing: this is the paywall working. To try it without paying, create a
test entitlement; see [Test entitlements](../monetization.md#test-entitlements)
and [Gating a command](../monetization.md#gating-a-command).

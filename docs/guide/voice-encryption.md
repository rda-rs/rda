# Encryption of voice calls

Discord calls are end-to-end encrypted, and RDA takes care of it. Read
this to show users that a call is private, or when joining fails.

## End-to-end encryption (DAVE)

Since March 1st, 2026 Discord supports only end-to-end encrypted calls in
voice channels, DMs, group DMs and Go Live streams. The encryption is
Discord's DAVE protocol: the members of a call form an MLS group, and
every sender encrypts each audio frame with its own key derived from the
group, so the voice server forwards frames it cannot read.

`rda::voice` implements DAVE protocol version 1; the `voice` feature
always includes it:

- The bot announces DAVE support when it connects. The voice server
  then either starts the call end-to-end encrypted, or without it when
  the channel does not use DAVE (stage channels are not in Discord's
  list of E2EE calls; the bot handles both).
- The bot joins the call's MLS group: it sends a key package, is added by
  the other members (or commits the group itself), and switches keys at
  the moments the voice server sets, also when members join or leave.
  When a group change cannot be applied, it asks the voice server to add
  it again.
- `join` returns once audio can be sent encrypted. A bot alone in the
  call gets a key only when someone joins; `join` then returns after
  about two seconds. Audio is never sent unencrypted into an end-to-end
  encrypted call: a frame without a key (alone in the call, or while the
  bot is re-added to the group) is dropped and counted in
  `call.stats().frames_dropped`.
- When the call is downgraded (a member without DAVE support joins
  during Discord's transition), the bot sends unencrypted frames from the
  moment the voice server switches, and encrypts again after an upgrade.

Members can check the encryption the same way they check other members:

- `call.voice_privacy_code()` is the call's 30-digit voice privacy code,
  the same for every member; it changes when someone joins or leaves,
  and is `None` while the call is not end-to-end encrypted.
- `call.verification_code(user).await` is the 45-digit verification
  code of the bot and that member. A member who verifies the bot
  compares it with the code their client shows. The bot uses a new
  identity key each time it joins a call's group, so the code changes
  after a reconnect.

The DAVE implementation adds a pure-Rust MLS stack to the build. A program
that uses the `rda-voice` crate on its own can leave it out (its `dave`
feature). It then announces no DAVE support, so channels that require it refuse the connection with close
code 4017: `join` fails with `DisconnectReason::DaveRequired` and the bot
leaves the channel.

## Connection behaviour

- The connection uses voice gateway version 8: it heartbeats with
  `seq_ack` and resumes after a dropped connection or a voice server
  crash without interrupting playback.
- A move to another channel, a new voice server, or a new main gateway
  session gets a fresh voice session automatically.
- When the bot is disconnected from the channel, or the channel is
  deleted, the call ends with `DisconnectReason::Kicked` or
  `CallTerminated`. After a rate limit disconnect (`RateLimited`) the call
  ends too; joining again is up to you.
- Packets are encrypted with AES-256-GCM when the voice server offers it,
  otherwise with XChaCha20-Poly1305. In end-to-end encrypted calls this
  transport encryption wraps the end-to-end encrypted frame.
- The calls' audio runs on a few mixer threads of the voice manager,
  paced on absolute 20 ms deadlines with timers independent of your
  async runtime, so a busy runtime does not make the audio stutter. A
  thread takes 16 calls before another starts, up to one thread per CPU
  core (`Voice::builder().calls_per_mixer_thread(n)` changes the 16). A frame more than 40 ms late
  is dropped (`call.stats().frames_late`) rather than played late. When
  playback ends, stops or pauses, five frames of silence are sent so the
  listeners' decoders do not blend the next sound into the last.

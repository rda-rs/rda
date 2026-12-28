# Several Lavalink servers

You need this when one Lavalink server is not enough, or when music must
go on while one restarts.

Add more nodes to spread the load and survive a node going down (feature
`lavalink`):

```rust
use rda::lavalink::Lavalink;
use rda::lavalink::node::NodeConfig;

Lavalink::builder()
    .node(NodeConfig::new("eu-1", "lavalink-1.internal:2333", "change-me"))
    .node(NodeConfig::new("eu-2", "lavalink-2.internal:2333", "change-me"))
    .build()?
```

- New players go to the least loaded connected node, judged by the load
  each node reports (playing players, CPU, missing audio frames).
- Each node session is resumable for 60 seconds
  (`NodeConfig::resume_timeout`): after a short network drop the node keeps
  playing and the client resumes the session.
- When a node's connection drops and another node is connected, its
  players move there and continue at the same position (a short gap is
  audible). If the node comes back with its session, the moved players are
  removed from it so nothing plays twice. A node that restarted gets its
  remaining players back.
- `lavalink.nodes()` shows each node's state and load. The bot's
  [metrics](metrics-list.md) have them too (`rda_lavalink_*`).

## Plugins of the node

An event of a plugin arrives as `Event::Unknown` with its `data`. For the
plugin's own routes, `lavalink.rest("eu-1")` gives the REST client of a node:
`rest.request(Method::Get, path, None)` returns the JSON. The session ID that
such paths contain is in `lavalink.nodes()`, and the node of a player in
`player.snapshot()`.

## Encrypted connections

`NodeConfig::secure` uses HTTPS and WSS, for a node behind a TLS proxy.
The certificate must come from an authority the operating system trusts.
For a certificate from a private authority, give the node its CA; that
turns TLS on too:

```rust
use rda::lavalink::node::NodeConfig;
use rda::tls::TrustRoots;

let ca = TrustRoots::from_pem(&std::fs::read("/run/secrets/ca.pem")?)?;
let node = NodeConfig::new("eu-1", "lavalink-1.internal:2333", "change-me")
    .tls_roots(ca);
```

When the node asks for a client certificate, add
`.tls_identity(rda::tls::Identity::from_pem(&certificate, &key)?)`.

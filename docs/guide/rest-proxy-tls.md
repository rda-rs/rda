# TLS for the REST proxy

You need this page when the bots reach the [REST proxy](rest-proxy.md) over a
network that you do not trust.

`--tls-cert-file` and `--tls-key-file` (PEM: the certificate followed by
any intermediates, and its private key in PKCS#8, PKCS#1 or SEC1 form)
make the data port speak HTTPS; the management port stays plain HTTP on
loopback. `--tls-client-ca-file` (PEM, one or more CA certificates) adds
mutual TLS: every client must present a certificate one of those CAs
issued, or the handshake fails and the request never reaches the proxy.
Client certificates can replace the proxy secret, or be added to it.
Certificates usually come from a private CA (cert-manager, Vault, a
service mesh); the files are read once at start-up, so restart the proxy
to load renewed ones.

The client needs `https://` and the matching settings:

```rust
# let builder: ClientBuilder = any();
use rda::http::proxy::{Identity, ProxyTls, RestProxy, TrustRoots};

let tls = ProxyTls::new()
    .trust(TrustRoots::from_pem(&std::fs::read("/run/certs/ca.pem")?)?)
    .identity(Identity::from_pem(
        &std::fs::read("/run/certs/bot.pem")?,
        &std::fs::read("/run/certs/bot-key.pem")?,
    )?);
let builder = builder.rest_proxy(RestProxy::new("https://rest-proxy:8443/api/v10").tls(tls));
# let _ = builder;
```

`trust` replaces the operating system's certificate store for the proxy
only; requests that go straight to Discord (interaction responses) keep
it, and never present the client certificate. Building the client fails
when TLS settings come with an `http://` proxy URL.

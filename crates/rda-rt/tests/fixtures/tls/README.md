# Test certificates

Certificates and private keys for tests only; never use them anywhere
else. They are valid until 2126 and were made with OpenSSL (EC P-256):

- `ca.pem`: the test CA (its key was discarded).
- `server.pem` / `server-key.pem`: issued by the test CA for `localhost`
  and `127.0.0.1` (server authentication).
- `client.pem` / `client-key.pem`: issued by the test CA (client
  authentication).
- `other-ca.pem`, `other-client.pem` / `other-client-key.pem`: a second CA
  and a client certificate it issued, which servers trusting only the
  test CA must refuse.

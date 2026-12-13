These keys and this certificate are public, for tests only, and must never protect anything.

They are checked in so the tests are deterministic and need no program outside cargo. Anyone can read them, so a token signed with one of these keys, or a connection served with this certificate, proves nothing.

They were made with OpenSSL 3.0.2:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out jwt-rs256-private.pem
openssl pkey -in jwt-rs256-private.pem -pubout -out jwt-rs256-public.pem
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out jwt-es256-private.pem
openssl pkey -in jwt-es256-private.pem -pubout -out jwt-es256-public.pem
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout tls-key.pem -out tls-cert.pem -days 36500 -subj "/CN=rapig test only" \
  -addext "basicConstraints=critical,CA:FALSE" \
  -addext "subjectAltName=DNS:localhost,IP:127.0.0.1"
```

No line of these files may start with `//`, because the repository checks that no line of `tests` starts with a comment marker. A key with such a line was made again.

| File | What it is |
| --- | --- |
| `jwt-rs256-private.pem` | RSA 2048 private key that signs the `RS256` test tokens |
| `jwt-rs256-public.pem` | its public key, the `key_file` of the `RS256` test endpoints |
| `jwt-es256-private.pem` | P-256 private key that signs the `ES256` test tokens |
| `jwt-es256-public.pem` | its public key, the `key_file` of the `ES256` test endpoints |
| `tls-cert.pem` | self-signed P-256 certificate for `localhost` and `127.0.0.1`, `CN=rapig test only`, `CA:FALSE`, valid for 36500 days |
| `tls-key.pem` | its private key, the `--tls-key` of the TLS tests |

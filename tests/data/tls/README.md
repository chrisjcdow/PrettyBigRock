# The test network's TLS certificate (tests only)

`tools/testnet.py` serves HTTPS on port 443 with `server.pem` and `server.key`; the self-test's
network service test trusts `test-ca.der` alone to check it (note 0043, section 2; note 0039,
section 6). Nothing else trusts this CA: it is not in any root store, and it must never be.

- `test-ca.der`, `test-ca.pem`: "PrettyBigRock TEST ONLY CA (never trust)", P-256, made
  18 December 2026 for ten years. Its private key was deleted once the server certificate was
  signed, so no other certificate can be made under it.
- `server.pem`, `server.key`: for `www.test.pbr`, `test.pbr`, 192.168.77.1 and `fd77::1`
  (serverAuth), P-256, signed by the CA above, valid until December 2036. The key is public
  here on purpose: it protects nothing.

To replace them (before 2036, or to change what they name), make a new CA and server
certificate the same way with OpenSSL, delete the CA's key, and update this file.

# fiat-crypto: proven field arithmetic, vendored

The `*_64.rs` files in this folder are **fiat-crypto**'s generated Rust, copied unchanged. They
are the one exception to "no third-party code" in `lib/crypto` (note 0039, Changes, 18 December
2026; DESIGN.md D8 and D13): the field arithmetic for the elliptic curves, which fiat-crypto
generates from a specification with a machine-checked proof that the code computes exactly
that, with no branches or memory look-ups that depend on the values.

- **Where from**: the `fiat-crypto` crate, version **0.3.0** (4 June 2025), from crates.io
  (`https://static.crates.io/crates/fiat-crypto/fiat-crypto-0.3.0.crate`, SHA-256
  `64cd1e32ddd350061ae6edb1b082d7c54915b5c672c389143b9a63403a109f24`, which is the checksum
  crates.io publishes for it). Its source is `https://github.com/mit-plv/fiat-crypto`.
- **Licence**: MIT OR Apache-2.0 OR BSD-1-Clause, at our choice (`COPYRIGHT`, `LICENSE-MIT`,
  `LICENSE-APACHE`, `LICENSE-BSD-1`; the authors are in `AUTHORS`). Each is compatible with
  `lib/crypto`'s MPL-2.0.
- **Which files**: the 64-bit ones for the fields and scalar fields we use:
  - `curve25519_64.rs`: arithmetic modulo 2^255 − 19 (X25519 and Ed25519);
  - `curve25519_scalar_64.rs`: modulo the order of Ed25519's group. **Not used yet**: `ed25519.rs`
    has its own arithmetic for that (`reduce` and `mul_add`), tested but not proven;
  - `p256_64.rs`, `p256_scalar_64.rs`: P-256's field and group order (ECDH, ECDSA);
  - `p384_64.rs`, `p384_scalar_64.rs`: the same for P-384 (ECDSA in certificates).
- **Unchanged**: `SHA256SUMS` holds each file's SHA-256, and `cargo xtask check` refuses the
  folder if a file differs from it or isn't listed. They have no `unsafe` and use only `core`.
  `mod.rs`, which is ours, includes them and turns off the lints their generated style trips.
- **Updating**: take a newer release the same way, check the crate's checksum against
  crates.io, copy the same files, write `SHA256SUMS` afresh, and run every test (the vectors and
  the cross-checks against RustCrypto and libcrux in the separate test workspace).

# Keys

Lists of the public keys a PrettyBigRock system trusts (docs/design/0042-releases-people-can-trust.md,
section 4), read by `lib/release`.

- `test/keys.txt`: what every image built from this repository trusts, unless it is a release. **Its
  secret halves are public on purpose**: they are made from the seed in `xtask/src/keys.rs`
  (`TEST_SEED`), so that anyone can build, sign and update a system of their own. Such a system says
  it is a development build, and nothing signed with these keys says anything about who made it.
- `release/keys.txt`, once the release keys are made (`cargo xtask keys new`), is what releases trust, and
  all they trust (`cargo xtask build --for-release`; the system then doesn't say that it is a
  development build).
  Their secret halves are never in here.

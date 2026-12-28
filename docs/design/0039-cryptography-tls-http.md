# 0039: Cryptography, TLS 1.3 and HTTP

Status: Accepted · 8 December 2026, accepted 8 December 2026 (from its key decisions) · Built 25 December 2026 (M8 stages 8a and 8b), but for HTTP's compression · Related: DESIGN.md sections 14 and 16 (Q5, which this
settles), notes 0002 (coding rules), 0033 (built to last), 0036 (random numbers), 0038 (the
network stack), 0042 (signing and updates); `docs/m8-plan.md` (Q4, Q6, Q14); milestone M8

## The problem

M8's "done when" fetches a page from a web server, and nearly every web server today speaks only
HTTPS: HTTP inside **TLS**, the protocol that encrypts a connection and proves which server is at
the other end. TLS rests on cryptography: hash functions, ciphers, key exchange and signatures.
The same cryptography signs releases and updates (note 0042) and, later, encrypts disks.

DESIGN.md's Q5 planned to write it ourselves, carefully, against published test vectors, as
high-stakes code. Chris agreed (plan Q4), and after asking whether AI's progress in cryptanalysis
should change anything, agreed plan Q14: post-quantum key exchange from the start, two signatures
on releases, algorithms that can be replaced, 256-bit keys where we choose, and a stage whose only
job is to break what we've written.

Cryptography fails quietly. A cipher with a bug still produces output that looks random; a
certificate check with a hole still accepts the right certificate. So this note is mostly about
how we know it's right.

## Key decisions

1. **Our own cryptography, in `lib/crypto`**, `no_std`, used by the kernel (note 0036), services,
   apps and host tools alike. Only standard, long-studied algorithms (section 1); nothing of our
   own invention, ever.
2. **Secrets never steer the program**: code handling a secret key takes the same time and touches
   the same memory whatever the key is ("constant time"), so it can't be learned by timing. Checked
   by tests that measure it (section 6), not just by reading.
3. **The processor's own instructions where it has them** (AES and carry-less multiplication on
   x86-64, including Roxy's i5-2300; ARMv8's cryptography extensions), with a constant-time
   software version beside each, and the two compared on every test vector.
4. **TLS 1.3 only, as a client first** (plan Q4), in `lib/tls`: a library inside the app, so an
   app's keys and data never pass through any other program. The server side comes in M14.
5. **Post-quantum key exchange first** (plan Q14): every connection offers **X25519MLKEM768**
   (RFC 10024) and uses it when the server agrees; plain X25519 and P-256 otherwise, which TLS
   1.3 requires.
6. **Certificates are checked strictly** (RFC 5280 and 9525) against **Mozilla's root store**,
   converted at build time from a pinned copy kept in the repository (plan Q4), honouring
   Mozilla's "distrust after" dates. A wrong clock is reported as "the clock isn't set", not as
   a bad certificate.
7. **Every format names its algorithms** (plan Q14): nothing in `lib/crypto`'s callers assumes
   one algorithm, so retiring one is an update, not a redesign.
8. **No resumption, no early data in M8**: each connection does a full handshake. Session
   resumption and 0-RTT (whose data can be replayed by an attacker) save a round trip, and are
   left until measured to matter.
9. **HTTP/1.1 as a client** in `lib/http`, enough for `fetch` and for downloads; HTTPS never
   redirected to plain HTTP. HTTP/2 and HTTP/3 wait for the browser (M15).
10. **A review whose only job is to break it** (plan Q14), before anything relies on `lib/crypto`
    or `lib/tls`: separate Claude sessions given the code and told to attack it; everything found
    is fixed and becomes a test. Outside review is still wanted before 2.0.

## The design

### 1. What `lib/crypto` has

| Kind | Algorithms | Standard | Used by |
|------|-----------|----------|---------|
| Hashes | SHA-256, SHA-384, SHA-512 | FIPS 180-4 | TLS, signatures, note 0036's pool, image checks |
| | SHA3-256, SHA3-512, SHAKE128, SHAKE256 | FIPS 202 | ML-KEM, SLH-DSA |
| Keyed hashes, key derivation | HMAC, HKDF | RFC 2104, 5869 | TLS's key schedule |
| Ciphers with authentication | AES-128-GCM, AES-256-GCM | FIPS 197, SP 800-38D | TLS (AES-128-GCM is TLS 1.3's one required suite) |
| | ChaCha20-Poly1305 | RFC 8439 | TLS; ChaCha20 also note 0036's generator |
| | AES-SIV-CMAC-256 | RFC 5297 | NTS (RFC 8915 requires it) |
| Key exchange | X25519 | RFC 7748 | TLS |
| | P-256 (ECDH) | SP 800-56A, FIPS 186-5 | TLS (required by RFC 8446) |
| | ML-KEM-768, ML-KEM-1024 | FIPS 203 | TLS (in X25519MLKEM768); our own long-lived uses (1024) |
| Signatures, checking | ECDSA P-256 and P-384; RSA (PKCS #1 v1.5 and PSS, 2048 to 8192 bits); Ed25519 | FIPS 186-5, RFC 8017, RFC 8032 | Certificates; TLS handshakes |
| Signatures, making and checking | Ed25519; SLH-DSA at its 256-bit level (SLH-DSA-SHAKE-256s) | RFC 8032, FIPS 205 | Releases and updates (note 0042) |

**Not included**, deliberately: anything TLS 1.3 removed (RSA key exchange, CBC ciphers, SHA-1
and MD5 in signatures, RC4, 3DES); our own variants of anything; RSA private-key operations
(nothing in M8 needs to sign with RSA, and it is the hardest to make constant-time).
**Considered next**: ML-DSA (FIPS 204), for post-quantum certificates when the web adopts them.

**Shape of the library**: each algorithm a small module with a plain interface (`Sha256::new`,
`update`, `finish`; `Aes256Gcm::seal(key, nonce, aad, data)`); keys are types of their own that
wipe themselves when dropped (written with volatile writes, so the compiler can't remove them) and
can't be printed. Every public function is named by what it does, and the low-level pieces stay
private.

### 2. Constant time

The rules, for any code that touches a secret (a key, a private value, a plaintext being compared):

- no `if`, `match` or loop whose condition depends on a secret; no array index that depends on one
  (AES's usual lookup tables are therefore out: the software AES is "bitsliced", working on all
  bits at once with logic operations);
- comparisons of secrets (a tag, a MAC) with `ct_eq`, which looks at every byte;
- selection with masks (`ct_select`), and a "value barrier" (an empty `asm!` the compiler can't see
  through) so the optimiser can't turn the masks back into branches;
- big-number arithmetic for elliptic curves in fixed-size limbs with no early exits; RSA
  *checking* uses public values only, so it may use ordinary arithmetic.

Checked by section 6's timing tests, and by review.

### 3. Certificates (`lib/x509`)

- **DER**, the binary encoding certificates use, parsed strictly: lengths in the shortest form,
  nothing trailing, sizes bounded (a certificate at most 16 KiB, a chain at most 8 certificates,
  a name at most 64 parts), every field we don't understand in a "critical" extension refusing the
  certificate. Fuzzed.
- **Path building** (RFC 5280, section 6): from the server's certificate to a root in the store,
  trying alternatives when a server sends an incomplete or odd chain, within bounded work;
  checking dates, basic constraints, key usage, the `serverAuth` purpose, name constraints, and the
  signature algorithms allowed (no SHA-1, RSA at least 2048 bits).
- **The name**: the host asked for must match the certificate's subject alternative names (RFC
  9525); wildcards only as a whole left-most label; IP addresses only against IP entries.
- **The clock**: a certificate's dates are checked against the wall clock. Before NTP (note 0038)
  has set it, if the battery clock is earlier than the release's build date, the error is
  `ClockNotSet`, so a person is told the real problem.
- **The root store**: `data/roots/` holds Mozilla's list (`certdata.txt`, from the Mozilla
  source, MPL-2.0), with its date and SHA-256 recorded; `cargo xtask roots` converts the roots
  trusted for websites into a compact table built into `lib/tls`'s users, with Mozilla's
  "distrust after" dates. It is refreshed with each release, and listed in DESIGN.md section 14
  as data.
- **Revocation** (a certificate withdrawn before it expires): in M8, nothing beyond short-lived
  certificates and Mozilla's removals, as Let's Encrypt has moved away from OCSP. CRLite-style
  lists (Mozilla's compact revocation data) and Certificate Transparency checks are open
  questions.

### 4. TLS 1.3 (`lib/tls`)

A **client** following RFC 8446 strictly, built "sans-I/O" like `lib/net` (note 0038): it is given
bytes received and asked for bytes to send, so it is tested and fuzzed without a network.

- **Offered**: cipher suites `TLS_AES_128_GCM_SHA256`, `TLS_AES_256_GCM_SHA384`,
  `TLS_CHACHA20_POLY1305_SHA256` (AES first where the processor has AES instructions, ChaCha20
  first where it doesn't); groups X25519MLKEM768, X25519, secp256r1, with key shares sent for
  X25519MLKEM768 and X25519 (about 1.2 KB, so the first message stays in one packet or two);
  signature algorithms ECDSA P-256/P-384 with SHA-256/384, RSA-PSS with SHA-256/384/512, Ed25519,
  and RSA PKCS #1 v1.5 only inside certificates.
- **Extensions**: server name (RFC 6066), ALPN (RFC 7301, `http/1.1`), supported versions, key
  share, signature algorithms, record size limit (RFC 8449). A HelloRetryRequest is handled
  once.
- **Never**: TLS 1.2 or older (the connection fails with a clear error), renegotiation,
  compression, 0-RTT, resumption (decision 8).
- **Failing closed**: any unexpected message, field, length, extension or alert ends the
  connection with the alert the RFC names, and the app gets an error saying which (`Certificate`,
  `Protocol`, `Version`, `ClockNotSet`, `Closed`).
- **Key update** (RFC 8446, section 4.6.3) honoured, and asked for after 2^24 records with one key.
- **Encrypted Client Hello** (hiding which website is asked for from anyone watching) is an open
  question; it needs DNS's HTTPS records.

`lib/socket` (note 0038) gains `TlsStream`, which wraps a connected socket: `TlsStream::connect(
network, host, port)` does the TCP connection, the handshake and the certificate check in one
call, and then reads and writes like the socket.

### 5. HTTP/1.1 (`lib/http`)

A client following RFC 9110 and 9112: `GET` and `HEAD` in M8 (`POST` when something needs it);
`Content-Length` and chunked bodies; redirects followed up to 10 times, never from `https` to
`http`, and never to a different port's plain HTTP; time limits for connecting, for the headers
and between bytes of the body; limits on header size (64 KiB) and count (100). Bodies are streamed
to the caller, so a download of any size uses fixed memory. Compression (`gzip`, with note 0040's
inflate) once that exists. HTTP's parsers are fuzzed.

The shell's **`fetch URL [FILE]`** prints the page or saves it.

### 6. How we know it's right

- **Test vectors**: NIST's (CAVP and ACVP, for SHA-2, SHA-3, AES, GCM, ECDSA, RSA, ML-KEM, SLH-DSA),
  the RFCs' own (7748, 8032, 8439, 5869, 5297, 8448 for whole TLS handshakes), and **Wycheproof**
  (Google and the C2SP project: thousands of tricky inputs that broke other libraries), kept in
  `tests/data/crypto/` with their licences. Every vector passes in both the hardware and software
  versions.
- **Cross-checks** against OpenSSL on the host (as RockFS is checked against `tools/rockfs.py`):
  random inputs, hashed, encrypted, signed and checked by both, answers compared.
- **Timing tests** (decision 2): for each secret-handling function, a host test in the style of
  "dudect" runs it millions of times with two classes of secret (fixed and random) and checks the
  timings can't be told apart statistically; run nightly, since they are slow.
- **Fuzzing**: DER, certificates, every TLS message, HTTP; and differential fuzzing, where the
  same random input goes to our code and to OpenSSL and the answers must agree.
- **TLS against real servers**: in the tests, OpenSSL's test server (`openssl s_server`) on the
  host with a test certificate authority, in every suite and group, with certificates that are
  wrong in every way section 3 checks (expired, wrong name, wrong purpose, untrusted root,
  truncated chain); on Roxy, real websites.
- **The review that tries to break it** (decision 10): after `lib/crypto`, `lib/x509` and `lib/tls`
  pass all of the above, separate Opus sessions, each given one part and the instruction to find a
  way to make it accept what it should refuse, leak a secret, or crash. Each finding becomes a
  test before it is fixed. The stage isn't done until a round finds nothing new.

### 7. The clock, proved (NTS, RFC 8915)

Added 25 December 2026. Plan Q6 agreed NTS "once TLS works, preferred over plain NTP", and note
0038, section 8, that the clock is then "stepped on NTS answers alone". This says how.

**What it is.** A TLS connection to the time server (port 4460) proves who it is by its
certificate and gives both ends the same two keys, with eight one-use *cookies*. NTP questions
then carry a cookie and an authenticator (AES-SIV), and an answer that isn't proved is ignored.

**Where.** In the network service, on its own stack: `lib/net`'s `wire/nts.rs` (the formats),
`nts.rs` (agreeing on keys, with `lib/tls` and Mozilla's roots) and `ntp.rs` (asking, and
deciding). `lib/tls` gains `Client::export` (RFC 8446, section 7.5) for the keys.

**Which servers.** Two, by the two operators the plan names: Cloudflare (`time.cloudflare.com`)
and Netnod (`nts.netnod.se`). They are asked whatever DHCP says, beside the plain servers DHCP
names (or `pool.ntp.org`'s): DHCP can't name an NTS server, and whoever answers DHCP is exactly
who might lie. The list is short because an operator must be willing: TimeNL's terms, for one,
forbid building its servers into a widely distributed product. A list of our own, or an
arrangement with an operator, is wanted before 2.0 has many users (open questions).

**What moves the clock.** (Rewritten 25 December 2026, after the review showed that the first
rules let one dishonest operator walk the clock away; see Changes.)

1. **A group is followed, not a server**: the servers whose answers agree to within 100 ms. A
   plain server has one vote and a proved one two, and an address has one voice however many
   lists it is on. The clock follows the largest group only if it has **more than half of all
   the votes, or two proved servers**; and a single server only if **nobody else** has answered
   or is expected to. Otherwise it is left alone. So a liar has to agree with
   somebody honest, which is then as far as it can lead the clock; and someone who forges every
   plain server still can't outvote two that prove what they say.
2. **A step** (128 ms or more) also needs **three votes**: two proved servers, or one and a plain
   one that agrees with it, but never one server alone. A proved server is honest about who it
   is, not necessarily right. A group with too few votes for that slews the clock by 128 ms a
   round instead, so that a lone server can still bring back a clock that drifted while the
   network was away (but not one that drifts by 100 parts per million and is offline for hours
   each day: that takes servers enough to step it).
3. **Once any proved answer has arrived**, until the service restarts, plain servers alone can
   never step the clock, and can slew it by at most **half a second in all**, and that only while
   no proved server answers. Someone who blocks NTS later gains hardly anything; if it stays
   blocked, the clock runs on by itself (a second or so a day, at worst a few).
4. Until every NTS server has had its first try (at most 20 seconds, from when there is a DNS
   server to find them with), plain servers can't step the clock.
5. **Nobody holds up the others**: servers' first answers are waited for at most 12 seconds, and
   plain ones not at all once two proved ones have spoken.
6. **Nothing asked before the clock was moved counts after it**, nor while a slew is still going
   on, and no answer from before this system was built counts at all.
7. **Servers are asked in rounds**, all at the same time, about every 17 minutes: a poor clock
   drifts a tenth of a second between rounds, so answers taken at different times would seem to
   disagree.
8. **There are always enough to ask**: DHCP's servers, and always `2.pool.ntp.org`'s too, four of
   each address family. A clock that is years out can't check a certificate, so it needs three
   plain servers that *answer*: DHCP seldom names so many, those it names may be dead, and a
   machine with an IPv6 address often has no way to the IPv6 internet. The list is made afresh
   on each network.
9. **Everyone who wasn't answering is asked again when the network comes back**, NTS servers and
   plain ones; but a server that asked to be left alone is, even if it leaves the list and returns.

This is `lib/net`'s `Timekeeper`, which the network service drives. It is there, and not in the
service, so that tests can run it on simulated networks.

**What is left.** With one NTS operator unreachable and no plain server answering, there is nobody
to contradict the other: if dishonest, it can move the clock about ten seconds a day. With
somebody to contradict it, it can't move the clock, but it can stop it being corrected (by
disagreeing with everyone), and the clock then runs on by itself: a few seconds a day at worst.
Someone who controls the network can do the same by blocking NTS, and beyond that move the clock
by about a second and a half in all (a second by delaying answers, which NTP can't tell from
distance, and rule 3's half). An operator could also be in the pool under another address, and so
agree with itself.

**Measured** in simulated worlds (`lib/net/src/ntp_world_tests.rs`: clocks that drift, servers with
delay, jitter and losses, and random dishonest strategies): over 28 days, every ordinary network,
even with one server and a clock that drifts by 100 parts per million, keeps the time to within
0.14 s while it is up. `timekeeper_tests.rs` has the networks: links that come and go, DHCP's lists,
servers that are dead, IPv6 that leads nowhere, and clocks a year out.

**A clock too wrong to check a certificate** (a flat battery, years out). NTS then fails, because
the certificate seems not yet valid or long expired, and rule 2 isn't in force yet: three plain
servers step the clock, and NTS is tried again at once, this time with a clock that can judge the
certificate. Whoever controls the network at that moment can still set a false time, and
make good only a certificate that was once valid and whose key they hold.

**What it doesn't do**: stop someone from blocking NTS from the first moment (the clock is then as
good as plain NTP, and `net` in the log says so), or from delaying answers, which NTP bounds by the
round trip.

**Checked by**: the formats against a server written from the RFC in the tests, with every bit of an
answer changed in turn; the rules above, with servers that lie; `tools/testnet.py`'s own NTS
server, written separately in Python, in the boot tests; and the fuzzers.

## Alternatives considered

- **Borrowing a library** (BoringSSL, rustls with its cryptography): far better tested than ours
  will be at first; but D13, and the borrowed code would be the largest piece of the system we
  didn't write. Q5's plan stands, with section 6 as the price.
- **TLS 1.2 as well**: about twice the protocol, with older, riskier choices; nearly every server
  offers 1.3.
- **A TLS service** that every app connects through: one place for certificates and keys, but
  then every app's plaintext passes through one process, which becomes the best target in the
  system. A library keeps each app's secrets in the app.
- **Only post-quantum key exchange**: many servers don't offer it yet, and ML-KEM is young; the
  hybrid keeps X25519's protection if ML-KEM falls.
- **Lookup-table AES**: faster in software, but leaks the key through the cache's timing.

## Open questions

- NTS servers of our own, or an operator's agreement, before 2.0 has many users (section 7).
- Certificate Transparency and compact revocation lists (CRLite).
- Encrypted Client Hello, after DNS HTTPS records.
- ML-DSA, when post-quantum certificates arrive.
- Session resumption, if handshakes are measured to cost too much.
- A shared root store for every app (a service, or a file in the system volume), instead of one
  built into each program that uses TLS, when there are more than a few.
- Whether a site on the internet may redirect to, or an app fetch from, this machine or its
  private network (browsers are adding a permission for it): `fetch` follows such redirects on
  port 80 today.
- A least speed for a body, or a way to stop a `fetch`: a server that sends a byte every 29 s can
  hold one for as long as it likes (it uses no more memory for that).
- Asking the processor to keep its own instructions constant-time: ARM64's `DIT` bit and Intel's
  DOITM, both the kernel's to set, on processors new enough to have them (neither Roxy nor, as
  far as we know, the Pi 5 is).
- Following secrets through the machine code (see Changes, 25 December 2026) in CI, beside the
  timing tests.
- Checking a proved time against the dates of the certificate that proved it (RFC 8915 suggests
  it), which would close section 7's last gap a little more.
- Who outside the project could review `lib/crypto` before 2.0.

## Changes

- 26 December 2026: **the first nightly timing run reported a leak on ARM64** in checking whether a P-256
  private key is in range (`t` near 9 in all three rounds). The function hadn't changed since it passed
  with 122 million measurements the day before, and its machine code branches only on the answer. The test
  made the fixed key in more steps than the random ones, so the two lay in different parts of memory, and
  the copy made just before the clock starts could finish at different times. Every secret now waits in
  one list, both classes alike. A long run with the corrected
  test, 99 million measurements on ARM64, found nothing (`t` at most 2.2), as it would if that was the
  cause.
- 26 December 2026: **a small difference that comes and goes, not yet explained.** Poly1305 with an
  all-zero key gave a `t` over 5 in some rounds of two long runs on x86-64, and in all three of one on
  ARM64 (11.3, 11.0, 13.7; about 0.007 of a clock tick), and nothing in the runs before. An ordinary
  fixed key showed nothing. So what P-256 showed above may be the same thing, and the reason given
  there may be wrong. The code has no branch or table that depends on the key. To tell the code from
  the measuring, there is now a subject that is handed the secret and never uses it, a way to wait
  until the secret's copy has reached the cache (`PBR_TIMING_SETTLE`), and a way to repeat a run many
  times over in fresh processes (the workflow's inputs).
  - **First answer** (24 fresh processes on each kind of processor, 145 million measurements each):
    Poly1305 showed nothing at all, on either; the ARM64 signal didn't come back. But
    **ChaCha20-Poly1305 on x86-64** gave scores of 3 to 8 in most runs, and wherever the details were
    printed the all-zero key was the faster, by 0.01 to 0.06 of a tick. Never over the line in all three
    rounds of a run, so never called a leak: the rule misses a small difference that is always there.
    The test now also adds its rounds together, with their sign, and has the two controls for that
    function too.
  - **Second answer** (12 fresh processes on each, about 60 million measurements a run, each also
    settled): nothing, for the real key or either control. The rounds together gave at most 3.6 on
    ARM64 and 3.1 on x86-64, one run each, the rest under 3. So the difference is neither confirmed
    nor explained; the nightly run goes on looking.
- 25 December 2026 (stage 8b): **the review that tries to break it, round 1**: seven sessions, a
  part each. What it found, and what changed (the kernel's generator is in note 0036):
  - **Secrets left in memory.** Hash states, HMACs and GCM's hash key wipe themselves when
    dropped, as section 1 promised of every key. Keys and shared secrets are `wipe::Secret`s,
    kept on the heap, because moving a value in Rust leaves its old bytes behind. Tests search
    the stack and freed memory after signing, key agreement, ML-KEM, SLH-DSA and a handshake
    (`residue.rs`, `leftovers.rs`, `secrets.rs`). They can't cover every compiler and register.
    Round 2 found the same secrets in other forms (a hash's state, a point before its last
    division, a key word by word), which no wiping of variables can reach. So the outermost
    function of each piece of secret work clears the stack it used (`wipe::clearing_stack`), and
    every hash finishes in place, by `&mut self`.
  - **P-256's private keys were compared with the curve's order by a loop that stopped early**;
    now the time says nothing.
  - **Ed25519's rule**, written down: canonical encodings, no points of small order, and the
    equation without RFC 8032's factor of 8.
  - **Certificates.** A version 1 certificate no longer counts as a CA, which had let anyone with
    an old server certificate issue for any site. RSA exponents are at most 32 bits, a signature
    is checked once however often a search comes back to it, and comparing names with constraints
    has a limit: a stranger's certificates could keep the caller busy for half a minute.
    Constraints cover directory names, and a name of a kind that is constrained but not compared
    refuses the certificate; neither a wildcard nor a final dot gets round an exclusion. A clock
    earlier than the build is never used, even when the dates would pass. A root's own dates and
    path length count, and TUBITAK's root is held to `.tr`, as Mozilla does in its code rather
    than in `certdata.txt` (`IMPOSED` in `xtask/src/roots.rs`, to compare at each refresh). An
    extra certificate that can't be read no longer spoils a good chain.
  - **TLS.** Nobody could be accepted as a server, or read anything. But a cut connection
    looked like a proper end: `TlsStream` now says `Truncated` unless the server said it was
    done, so half a page is never taken for a whole one. "Closing" before the handshake is done
    is a failure (it could be forged, in the clear). Time limits hold against a server that sends
    records with nothing in them, of which 32 in a row are too many. A failed connection
    forgets its keys, and an error stays the answer. Asked for new keys many times, we answer
    once, before our next data. A cookie is at most 4 KiB. Smaller strictnesses are in
    `lib/tls/tests/malicious_server.rs`, whose server can send anything at all.
  - **HTTP and `fetch`.** Section 5's rule about redirects to other ports' plain HTTP wasn't
    kept, and now is; `mailto:` and other schemes aren't taken for pages. Trailers have the
    head's limits, chunked coding isn't taken from HTTP/1.0, and an error is final. The head must
    come within one 30 s wait. `fetch` reads URLs with `lib/http` alone: its own reader sent
    `#fragments`, which may hold secrets. Only 200 and 203 are saved: 206 is part of a page, and
    204 nothing.
  - **The clock** (section 7, whose rules are rewritten). The middle of two proved servers was
    whichever was *later*, and nobody had to agree with it for small corrections: one dishonest
    operator could move the clock ten seconds a day, or hold a wrong one where it was. Also: an
    address on two lists had three votes and could step the clock alone; blocking NTS handed small
    corrections to whoever forged the plain servers; an answer to a question asked before a step
    was read as half a step more; and one server saying "ask less often" held up all the others
    for an hour and three quarters. A forged "I don't know your keys" no longer beats the real
    answer, keys that never work are asked for less and less often, and 2040 isn't read as 1904
    by a clock that starts at 1970. The attacks are `lib/net/src/ntp_hostile_tests.rs`.
  - **The clock again, in round 2**, which simulated about 85,000 days of it: a dishonest operator
    outvoted the one honest plain server that contradicted it, and some honest networks (one
    server; a poor clock; a night offline) were never put right once 128 ms out. Rules 1, 2 and 6
    changed, and 7 and 8 are new.
  - **Round 3**, two sessions on round 2's changes, found nothing above "low" in the
    cryptography, certificates, TLS or HTTP. In the clock it found that round 2 had broken
    something: of the four pool servers asked, two were IPv6, so on a network without IPv6 a
    clock that was years out never had the three votes to be put right. That logic was in the
    network service, where nothing tested it; it is now `Timekeeper`, with rules 8 and 9.
  - **Round 4**, on the clock alone, found nothing above "low" in its rules: on a network whose
    router is its DNS server, the NTS servers' first try was made before there was an address to
    make it from, and counted; half an answer from the pool was kept for a day. It did find two
    older faults in what the clock stands on, the IPv6 addresses and the resolver (note 0038).
  - **Decided along the way**: the constraints policies put on paths (`policyConstraints`,
    `inhibitAnyPolicy`) are ignored even when critical, as browsers do; "any purpose" counts as
    "for servers", as RFC 5280 allows; there is no list of public suffixes, so `*.co.uk` would
    match, and it is the CAs that must not issue it.
  - **Timing, in the machine code.** Every function that touches a secret was run in an emulator
    that follows secrets through the shipped programs, on both processors, in debug and release
    builds. It found nothing an attacker could use, only the P-256 comparison above. With the
    value barrier turned off it found several leaks at once, so the barrier is needed. It also
    showed that `cargo xtask timing` can miss one: an address chosen by a secret bit.
    Two limits: fiat-crypto's own last subtractions have no barrier (harmless in every build
    tried), and how long a TLS record's padding is can be seen in the time taken to find its end,
    as in most TLS libraries.
  - GCM refuses messages over 64 GiB and AES-SIV more than 126 pieces of associated data, as their
    standards say.
- 25 December 2026: the **record size limit** (section 4) is offered, and a server's kept to.
- 25 December 2026: **NTS** (section 7, new) is designed and built. Chosen while designing it, for
  Chris to look over: the two servers, the votes, and that plain servers can never step the clock
  again once a proved answer has arrived.
  - Checked with the real servers by `lib/net/tests/real_nts.rs`, which is only ever run by hand:
    both agreed on keys and proved their time. Netnod's names another address and port for it.
  - **A server that doesn't answer no longer holds up the others**: the client used to wait for
    every server's first four questions, so one dead server could delay the clock by minutes.
  - On a network with IPv6 alone, where nothing names a plain NTP server, NTS sets the clock.
- 25 December 2026: **the timing tests** (section 6) are `lib/crypto/tests/timing.rs`, run by
  `cargo xtask timing`: a few seconds a function in CI on x86-64 and ARM64, two minutes each night.
  Two controls that leak on purpose must be caught, or the run fails.
  - **They found a leak in Ed25519 signing.** Reducing a number modulo L chose with a mask that
    had missed the value barrier, and the compiler had made it a branch. The numbers reduced are
    the signature's one-time secret and its use with the key, and a few bits of that secret, over
    many signatures, give the key away. Nothing released has signed with it. Fixed with
    `hidden`; the difference, up to 267 standard errors before, is now 2 in three times as many
    measurements.
  - **Not measured**, with the reasons in the file: checking (public), Argon2id (its second half
    depends on the password by design), and SLH-DSA signing (too slow; its choices are public).
- 25 December 2026: **AES and `PMULL` instructions on ARM64** (`lib/crypto/src/aes_arm.rs`), used
  when the kernel says every core has them (interface 1.8, note 0007, section 1). `lib/crypto`
  depends on `granite` there, and only there, to read that word. The program self-test compares
  them with the software in QEMU on every boot, and CI runs every vector on an ARM64 machine.
- 25 December 2026: **`lib/crypto`, `lib/x509`, `lib/tls` and `lib/http` are MPL-2.0**, settling
  the open question (Chris left the choice to Claude). They end up inside apps, like `lib/socket`,
  so D16's reason applies: under the GPL, only GPL-compatible apps could use our TLS, and the
  others would bring a TLS of their own. `TlsStream` stays in `lib/tls` all the same, so an app
  that only wants a socket doesn't carry TLS and the root store.
- 22 December 2026 (stage 8a, as built): the AES instructions, Wycheproof, HTTP and `fetch URL
  FILE`.
  - **AES-NI and PCLMULQDQ on x86-64** (`lib/crypto/src/aes_x86.rs`): AES-128-GCM at 993 MB/s
    on Impala against 7 in software, and ChaCha20-Poly1305 at 392, so TLS offers AES first where
    `aes::fast()` says the instructions are there. Every vector runs through both versions. The
    kernel is built without the XMM registers and keeps the software.
  - **ARM64 still uses the software**: a program there can't ask the processor what it has
    (`ID_AA64ISAR0_EL1` is the kernel's to read), so the kernel must tell it first.
  - **The value barrier** (section 2) is `lib/crypto/src/hide.rs`. Every bit that chooses
    between two secret values goes through it (but inside fiat-crypto): the curves' selections and swaps, ML-KEM's
    reductions, message bits and rejection, Poly1305's last step, software GHASH, and comparing
    tags. It costs nothing that can be measured.
  - **Wycheproof's vectors** (about 6,800 cases across 13 algorithms) are in
    `tests/data/crypto/wycheproof` and pass.
  - **Ed25519 refuses public keys and signature points of small order.** RFC 8032 allows them;
    with such a key one signature can pass for many messages, which a signed release must not
    allow.
  - **`lib/http`** is as section 5 says. It also skips interim answers (1xx), and refuses
    control characters in header values and the status text (the shell shows both) and a host
    made of anything but a name's or an address's characters. Its fuzz target checks that a
    response reads the same however its bytes are split. Compression is still to come.
  - **`fetch URL FILE` writes through a draft** (note 0035) as the page arrives, so the file
    changes in one step at the end, or not at all: a failed fetch, or an answer that isn't a
    success (2xx), leaves an old file as it was and no new one. On RockFS memory stays fixed. A
    FAT32 draft is kept in memory by its server, so there a page can be at most 16 MiB
    (note 0035, Changes).
- 18 December 2026 (stage 8a, as built): what building `lib/crypto`, `lib/x509` and `lib/tls` taught.
  - **`TlsStream` is in `lib/tls`** (its `stream` module, programs only), not in `lib/socket` as
    section 4 says: `lib/socket` is MPL-2.0 (DESIGN.md D16, app-facing) and `lib/tls`, `lib/x509`
    and `lib/crypto` are GPL, so a TLS stream in `lib/socket` would put GPL code into every app
    that uses the network. Whether the three should be MPL-2.0, being app-facing too, is Chris's
    to decide (open questions).
  - **"When the system was built"** (section 3's clock check) is the last commit's time, which
    `cargo xtask` gives program builds as `PBR_BUILT`, so builds stay reproducible (note 0042).
  - **Mozilla's roots**: three are self-signed with SHA-1, which is refused everywhere else; a
    root's own signature is never checked, so `Certificate::parse_root` records it as unchecked.
    One root (Microsec's e-Szigno TLS Root CA 2023) has a P-521 key, a curve section 1 doesn't
    include, and is left out (fiat-crypto has P-521's field, should it be wanted).
  - **ChaCha20-Poly1305 is offered first** until the AES instructions (decision 3) are used: the
    constant-time software AES is correct but slow.
  - **Tested so far**: every algorithm against its standard's vectors (taken from the documents'
    text by script) and OpenSSL 3.5 or Python's `cryptography`; RFC 8448's handshake trace for
    the key schedule and records; the client against `openssl s_server` with every key type,
    suite and group (the hybrid, X25519, and P-256 through a HelloRetryRequest) and the ways a
    certificate is refused; certificates and the client fuzzed; and HTTPS in the self-test,
    through PrettyBigRock's own stack, to `testnet.py`'s HTTPS server (test CA in
    `tests/data/tls`). Still to come: the AES and carry-less multiplication instructions, the
    timing tests, Wycheproof's vectors, `lib/http`, and the review that tries to break it.
- 18 December 2026: **the open question on proven code is settled** (Chris chose this, before
  stage 8). The elliptic-curve field arithmetic (for X25519, P-256, P-384 and Ed25519) comes
  from fiat-crypto: its machine-generated, formally proven Rust, vendored as source in
  `lib/crypto/src/fiat/` with its origin, version and licence recorded, and no crate dependency,
  as a narrow exception to D13. ML-KEM is our own (its arithmetic, modulo 3329, is small), checked
  against NIST's vectors. RustCrypto and libcrux are test oracles in a separate workspace that is
  never shipped. The curves' formulas, the protocols, the API and the hardware paths stay ours.
- 8 December 2026: accepted by Chris from its key decisions.
- 8 December 2026: first draft.

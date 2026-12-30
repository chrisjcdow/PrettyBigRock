# 0038: The network stack, and the network as a capability

Status: Accepted · 8 December 2026, accepted 8 December 2026 (from its key decisions) · Built 18 December 2026 (M8 stage 7), reviewed and mended 26 December 2026; not yet tried on Roxy · Related: DESIGN.md sections 7.1, 8 and 9, notes 0008 (rings),
0013 (the wall clock), 0017 (manifests and rules), 0025 (the permissions viewer), 0032 (the
log), 0033 (built to last), 0034 (being told), 0036 (random numbers), 0037 (network devices),
0039 (TLS and HTTP); `docs/m8-plan.md` (Q3, Q5, Q6, Q7); milestone M8

## The problem

Note 0037 moves frames to and from network cards. This note turns frames into what programs use:
an address on the network, names looked up, connections to other computers, and the right time.
It also decides what DESIGN.md section 7.1 promised: **the network is a capability**, so an app
that wasn't given it can't send a single packet or look up a single name.

It is the first part of PrettyBigRock that strangers talk to whenever they like. Every byte that
arrives is hostile until it has been checked, at whatever rate it arrives, and a mistake here is
reachable from the whole internet. So the protocols are written as a library with no I/O, which
can be tested and fuzzed on the host at millions of packets a second, and the service around it
is kept small.

## Key decisions

1. **One service, `services/net`, runs the whole stack**: every card, every address, every
   connection. The protocols are a separate library, `lib/net`, which never touches a device, a
   clock or a capability: it is given packets and the time, and answers with packets to send and
   events. That makes it testable on the host, deterministic, and fuzzable as a whole.
2. **Following the RFCs strictly** (section 2's table): every "must" kept; each "should" we
   don't follow listed with the reason; anything malformed is dropped and counted, never
   guessed at. Accepting broken input "to be helpful" is how most network attacks start
   (RFC 9413).
3. **IPv4 and IPv6 together.** IPv4 by DHCP; IPv6 by SLAAC (an address a machine makes for itself
   from what the router announces), with addresses that don't reveal the card's hardware address
   (RFC 7217) and changing temporary addresses for outgoing connections (RFC 8981). DHCPv6 only
   when a network turns out to need it. Connections to a name try both, as browsers do (Happy
   Eyeballs, RFC 8305).
4. **Privacy by default.** The DHCP client sends nothing that identifies the machine or its user
   (RFC 7844's anonymity profile: no host name, no user name).
5. **The network as a capability, at three levels** (plan Q3): `network local` (the local
   network only), `network internet` (anywhere), `network listen PORT` (accepting connections;
   system apps only in M8). An app's manifest asks; the user's rules and the permissions viewer
   show and can refuse it; taking it back closes every socket the app has.
6. **Names are looked up by the service, never by apps.** An app asks for a name and gets
   addresses; it can't send a DNS question of its own. One cache serves everyone, answers are
   checked in one place, and an app with only `network local` can't smuggle data out through
   DNS questions (it can look up only local names).
7. **Each socket is a capability.** A TCP connection's data moves through two byte-stream rings
   (note 0008) in memory **the app creates**, so its buffers come out of the app's own budget,
   and a greedy app can't exhaust the service's memory. Everything the service keeps per app is
   capped.
8. **Floods are expected**: hash tables keyed with a secret (note 0036), SYN cookies when half-open
   connections pile up (RFC 4987), fragments limited in number, size and time, caches with fixed
   sizes, error messages rate-limited. A flood may slow the network; it can't stop the machine
   or grow memory without bound.
9. **The clock comes from NTP** (plan Q6), adjusted by the kernel smoothly through a new call
   (kernel interface 1.7), stepping only when several servers agree. NTS, its authenticated form,
   replaces it once TLS works (note 0039).
10. **One thread to start**, an event loop, measured on Roxy at a gigabit; the connection table is
    shaped so it can later be split across cores by a hash of the connection (M14).

## The design

### 1. The parts

| Part | What it is |
|------|-----------|
| `lib/net` | The protocols: Ethernet, ARP, IPv4, IPv6, ICMP, ICMPv6 and neighbour discovery, MLD, UDP, TCP, DHCP, the DNS message format, NTP's. `no_std` with `alloc`, no I/O ("sans-I/O"): `Stack::receive(card, frame, now)`, `Stack::poll(now)`, and calls for sockets; each answers frames to send and events. Host-tested and fuzzed |
| `services/net` | The service: opens each card's `pbr.net` (note 0037), runs `lib/net`, serves `pbr.network` and `pbr.socket`, and runs the DHCP client, the DNS resolver and cache, and the NTP client |
| `lib/socket` | The app's side, on granite: connecting, the rings, reading and writing. M9's POSIX sockets are built on it |
| `pbr.network`, `pbr.socket` | The interfaces (section 6) |

The root program starts the network service after the device manager, and supervises it (note
0018): if it crashes it is started again, the cards are opened again, the addresses are obtained
again, and apps' sockets answer `Gone` (their connections are lost, as when a cable is pulled;
apps ask the sandbox manager for the network again and reconnect: Changes, 18 December).

### 2. The protocols and their RFCs

| Protocol | RFCs | Notes |
|----------|------|-------|
| Ethernet | IEEE 802.3, RFC 894, 2464 | Frames of type IPv4, ARP, IPv6; VLAN-tagged frames dropped (no VLANs in M8) |
| ARP | 826, 5227 | The neighbour cache is limited (256 entries a card) and filled only for addresses we asked about; address conflict detection before using a DHCP address |
| IPv4 | 791, 1122, 6864, 8900 | Fragments reassembled with limits (section 7); overlapping fragments drop the whole packet; no options accepted except as the RFCs require ignoring them; source routing never |
| ICMP | 792, 1122, 1191, 4821, 4884 | Echo answered (rate-limited); errors raised to the socket they concern; path MTU discovery with RFC 4821's probing, since many networks drop ICMP |
| IPv6 | 8200, 4291, 6724, 7217, 8981 | Extension headers: fragment, hop-by-hop (only to skip), destination options; routing header type 0 refused (RFC 5095); address selection by RFC 6724 |
| ICMPv6, neighbour discovery | 4443, 4861, 4862, 5942, 8106, 3810 | SLAAC; duplicate address detection; router advertisements with RDNSS (DNS servers); MLDv2 for the multicast groups IPv6 needs (note 0037's `set_multicast`) |
| UDP | 768, 8085 | Checksums always checked (IPv6 requires them; IPv4's zero checksum accepted as RFC 768 says) |
| TCP | 9293, 7323, 2018, 6298, 5681, 6582, 9438, 6528, 5961, 4987, 6691 | Window scaling and timestamps; SACK; retransmission timers; CUBIC for congestion (NewReno as its fallback); sequence numbers from a keyed hash and the clock (RFC 6528, keyed from note 0036); RFC 5961's defences against forged resets; SYN cookies. ECN and RACK later |
| DHCPv4 | 2131, 2132, 3442, 4361, 7844 | Leases renewed at T1 and T2; routes and DNS servers from options; the anonymity profile |
| DNS | 1034, 1035, 3596, 5452, 6891, 7766, 2308, 8020, 9520 | Section 4 |
| Happy Eyeballs | 8305 | Section 6 |
| NTP | 5905, 4330 | Section 8; NTS (8915) with note 0039 |

The table goes into `lib/net`'s README with, for each protocol, every "should" we don't do and why.

### 3. Addresses and routes

- **IPv4**: DHCP on every card whose link comes up (note 0037's `LINK`). Until a lease arrives,
  only a link-local address (169.254.x.x, RFC 3927) after 10 seconds with no DHCP server, as
  every system does, so two machines joined by a cable can still talk.
- **IPv6**: a link-local address at once (from RFC 7217's stable method, keyed by a per-machine
  secret kept in `/System/network/secret`, made from note 0036's generator on first start); then
  addresses for each prefix routers announce, a stable one and a temporary one for outgoing
  connections (RFC 8981), replaced daily.
- **Routes** come from DHCP and router advertisements; the stack keeps a small routing table per
  card and picks the source address by RFC 6724.
- **Several cards** work at once, each with its own addresses and routes. A machine doesn't
  forward packets between them (it isn't a router), and drops packets arriving on one card for
  an address on another (the "strong host" model, RFC 1122 section 3.3.4.2), which closes a
  class of attacks.
- **Fixed addresses** for servers (M14) will be a settings file; M8 has only DHCP and SLAAC.

### 4. Names (DNS)

- **A stub resolver** in the service: it asks the DNS servers DHCP and router advertisements
  named, over UDP, falling back to TCP when an answer is cut short (RFC 7766).
- Every question gets a random ID and a random source port (RFC 5452, from note 0036); an answer
  is accepted only from the server asked, to the port and ID used, for the question asked; any
  records in it outside what was asked are ignored ("bailiwick" checks).
- **The cache**: answers kept for their stated lifetime, at most a day; "no such name" kept as
  RFC 2308 says, a failure for five seconds (RFC 9520); at most 4096 entries, the least recently
  used going first. It is emptied whenever an address, a link or the list of servers changes: it
  belongs to the network it was filled on.
- **One question for everyone** who asks for a name at the same time, and once one family's
  addresses are in, a quarter of a second for the other's (some home routers never answer about
  IPv6).
- **Names an app may look up**: with `network internet`, any; with `network local` only, only
  names that stay on the local network: `localhost`, and `.local` names once multicast DNS comes
  (an open question). Nor may it send to ports 53 and 853 itself, except on its own machine: the
  home router's DNS server is on the local network, and passes questions on. (What else a
  router's own services would pass on for it, such as a web proxy, isn't stopped.)
- DNSSEC validation and encrypted DNS (DNS over TLS, RFC 7858, or HTTPS) are open questions for
  after note 0039.

### 5. The network as a capability

The **network service hands out capabilities**, and the **sandbox manager decides who gets
which**, as it does for files (note 0017):

| Manifest key | What the app may do |
|--------------|---------------------|
| `network local` | Connect to, and send to, addresses on its machine's own networks: addresses on a card's own prefixes (from DHCP and router advertisements), link-local addresses, and the local multicast and broadcast addresses. Look up local names only (section 4) |
| `network internet` | Connect to and send to any address; look up any name. Includes `local` |
| `network listen PORT` | Accept connections, or receive datagrams, on that TCP or UDP port (one line each). System apps only in M8 |

A UDP socket on a port the stack chose, which needs no `listen`, hears only from addresses it has
sent to (or, having sent to a group, from this network); over loopback, only from its own app or
one that may listen.

- The rules file (note 0017, section 5) gains `allow APP network local|internet`, `deny APP
  network`, `allow APP listen PORT`. A system app's manifest is granted unless a rule denies it,
  as for places.
- The sandbox manager holds the network service's `pbr.network.control` and, for each app
  launched, asks it for a capability badged with the app's grant (note 0013's watched badges;
  see Changes, 17 December). The service enforces the grant on every `connect`, `send`,
  `resolve` and `listen`; the app can't widen it.
- **Loopback** (127.0.0.1, `::1`) counts as `local`. Since only system apps may listen, an app can
  reach no other app over loopback: apps still don't talk to each other unless connected
  (DESIGN.md section 7.1).
- **Taking it back** (the permissions viewer's revoke, or the app ending): the badge is revoked,
  the service is told (a watched badge) and closes every socket made through it, at once:
  connections are reset, whatever was still to be sent, and lookups, pings and connections being
  made are given up.
- **The permissions viewer** shows each app's network level, and how many connections it has
  open; **`pbr.sysinfo`** gains the addresses, routes and DNS servers.
- **Coming later on the same capability**: narrower grants ("only api.example.com"), a per-app
  record of where it connected, and asking the user the first time an app wants the internet.
- **M8's built-in apps**: only the shell (for `fetch`, `ping`, `net`) has `network internet`, as the
  text shell and as the desktop's Terminal, which runs it in a window. No other app is given the network.

### 6. The interfaces

`pbr.network` is what an app holds; every socket it opens is a `pbr.socket` capability of its
own, which can be passed to another program like any capability.

```
interface pbr.network version 1;

/// Addresses for a name: IPv6 and IPv4, in the order RFC 6724 prefers.
@1 fn resolve(name: string<253>) -> (addresses: list<Address, 16>) error NetworkError;
/// A TCP connection to `host` (a name or an address in text) on `port`. Tries every address
/// as Happy Eyeballs says, within `timeout_ms`. The app gives the memory for the two rings
/// (section 6.1).
@2 fn connect(host: string<253>, port: u16, timeout_ms: u32, rings: handle<memory>)
    -> (socket: handle<pbr.socket>, remote: Address) error NetworkError;
/// A UDP socket, bound to `port` (0: any free port).
@3 fn udp(port: u16) -> (socket: handle<pbr.socket>) error NetworkError;
/// Accepting TCP connections on `port` (needs `listen` for it).
@4 fn listen(port: u16) -> (socket: handle<pbr.socket>) error NetworkError;
/// An echo request ("ping"); answers the round-trip time.
@5 fn ping(address: Address, timeout_ms: u32) -> (nanoseconds: u64) error NetworkError;
/// What this capability allows, for the app to explain itself.
@6 fn grant() -> (level: Level, ports: list<u16, 16>);
```

`pbr.socket` covers the rest: for TCP, `rings` (the doorbell), `shutdown` (no more to send),
`state` and the remote and local addresses; for UDP, `send_to(address, port, data)` and
`receive` (a datagram up to 65,507 bytes, with whom from) as messages in M8 (a ring of datagrams
when something needs the speed); for a listening socket, `accept` (a new `pbr.socket` and a
doorbell for when one is waiting). `NetworkError` names what went wrong in terms a person can
be told: `NotAllowed` (the grant), `NoNetwork` (no address yet), `NameNotFound`, `Refused`,
`TimedOut`, `Unreachable`, `Reset`, `Gone`, `PortInUse`, `TooMany`.

**6.1 TCP's rings.** The app creates one memory object (`2 × (C + 4096)` bytes, `C` a power of
two from 32 KiB to 2 MiB: each half a header page and a ring of `C` bytes) and gives it with
`connect` or `accept`, moving its original capability so that only the service can unmap it
(Changes, 17 December); the service maps it and sets the rings up. It holds two byte-stream rings (note 0008,
kind 1): what the app sends, and what it receives, each half the memory. The app writes into its
send ring and rings the doorbell; the service sends as the window allows. Received data in order
goes into the receive ring; the window the service advertises to the other end is exactly the
free space in that ring, so a slow app slows the sender, and nothing piles up in the service.
Both sides check the other's indexes (note 0008's rules); a broken ring closes the connection.

### 7. Limits

| What | Limit |
|------|-------|
| Sockets per app | 256 (all of an app's capabilities together, connections being made included) |
| Lookups, pings and unread datagrams per app | 32, 8 and 4 MiB |
| Connections in all | 16,384 in M8; when full, the one longest in TIME-WAIT makes room, or the one whose app let go of it longest ago |
| Half-open TCP connections | 1024; beyond that, SYN cookies (no state kept until the handshake completes) |
| Fragments being reassembled | 64 packets, 256 KiB in all, 30 seconds each (RFC 8900's advice), 16 packets and 128 KiB from one sender, 128 pieces a packet; the oldest makes room |
| Neighbour caches | 256 entries a card, entries only for addresses we asked about; at most 64 of them only to answer someone; never at a router's expense |
| DNS cache | 4096 entries |
| ICMP errors sent | 10 a second, then dropped (RFC 1812's token bucket, also for IPv6's 4443) |
| Router advertisements | 16 prefixes, 8 routers and 8 DNS servers a card; a new one takes the place of the stalest |
| IPv6 addresses | 64 a card, 4 temporary ones a prefix |

Every hash table is keyed with a secret from note 0036, made at the service's start, so nobody can
choose packets that land in one bucket. Each limit reached is logged once, at `warning`, and
counted in `pbr.sysinfo`.

### 8. The clock (kernel interface 1.7)

- **The kernel's wall clock** (note 0013) is the system data page's start time plus the monotonic
  clock. Kernel interface **1.7** adds **call 5, `clock_adjust(machine h, offset_ns, step)`**,
  needing a new right, **`CLOCK`** (bit 10), on the machine object, which the root program gives
  only the network service, at a new start-up role, 16 (`CLOCK`).
  - With `step` false the kernel **slews**: it moves the start time by at most 500 microseconds a
    second (NTP's own limit), so the clock never goes backwards and never jumps; with `step` true
    it moves it at once and signals the clock-change notification below.
  - A **clock-change notification**: programs that show or depend on the time (the taskbar clock,
    note 0034's watchers) are told when it steps, instead of finding out.
- **The NTP client** asks four servers (DHCP's and the pool's: note 0039, section 7, has the rules as they are now) at start and
  then every 17 minutes or so (backing off as NTP does), with RFC 5905's filtering of each server's
  answers. An offset under 128 ms is slewed; a larger one is stepped only when at least three
  servers agree to within 100 ms, and only forward or back by what they agree, so a single liar
  can't move the clock. At first start, with a battery clock years wrong, three agreeing servers
  are enough to step it any distance.
- **Writing the time back to the battery clock** (so the next start begins right) is the ACPI
  service's (the RTC is described in ACPI): an open question for when it matters; the battery
  clock is usually within seconds.
- **NTS** (RFC 8915): note 0039, section 7. Servers that offer it are preferred, and once one has
  answered, plain servers alone can't step the clock.

### 9. One thread, for now

The service runs one event loop: doorbells from cards, from app rings and from timers wake it; it
handles everything ready and sleeps. At a gigabit that is about 80,000 frames a second, a few
microseconds each, which one core manages. Measured on Roxy in stage 7 (a large download from
Impala; the throughput and the service's processor time recorded in DEVLOG). If one core isn't
enough, connections are split across threads by a hash of their addresses and ports; the
connection table is built for that from the start.

### 10. Commands in the shell

`net` (addresses, routes, DNS servers, cards and links), `ping HOST`, `lookup NAME`, and
`fetch URL` once note 0039's HTTP exists (until then, `fetch` makes a plain TCP connection and
sends an HTTP/1.0 request, enough for M8's stage 7 check against the test server).

## Testing

- **`lib/net` on the host**: each protocol against its RFC's examples; two stacks joined by a
  simulated wire that loses, reorders, duplicates and delays packets, transferring megabytes over
  TCP correctly; recorded packets from real networks (QEMU's and, later, Roxy's, captured with
  `tcpdump` on Impala); every limit in section 7 reached and held.
- **Fuzzing** (note 0033): one target for each parser, and one that feeds whole sequences of
  frames to a `Stack`, checking invariants (memory within limits, no panics, timers finite).
- **Cross-checks**: a Python test program on the host, building its packets by hand with only
  Python's standard library (no outside packages, as for every tool), talks to `lib/net` through
  a simulated wire, and to the real system through QEMU's socket network (note 0043).
- **The self-test boot**: DHCP gives 10.0.2.15 from QEMU; `resolve` of the host's test name;
  a TCP connection to the test runner's server on `10.0.2.2`; an app without `network` is
  refused; revoking the grant closes its sockets; the service crashed and restarted while a
  connection is open, which then answers `Gone`.
- **Hostile traffic** (note 0043): the Python test network, asked by the self-test, sends floods,
  bad checksums, overlapping fragments, out-of-window segments, forged resets, router
  advertisements and forged DNS answers through the machine's one card (note 0043's Changes,
  18 December); the system stays up, answers correctly, and its memory stays level.
- **The clock**: a fake NTP server in the tests that lies, in every way section 8 must resist.
- **Roxy** (stage 7's visit): an address from Chris's router, DNS through it, a connection out,
  `ping` from Harriet answered, the clock set by NTP, and the download measured.

## Alternatives considered

- **The stack in each app** (as unikernels do): no central place to share addresses and ports or
  enforce the grant.
- **A service per protocol** (IP, TCP and UDP as separate programs): more isolation in theory, but
  every packet would cross several programs, and a bug in TCP is just as reachable from outside
  either way. The protocols are one library; the service is the boundary.
- **A borrowed stack** (smoltcp, lwIP): D13, and neither is built for strict RFC conformance with
  our capability model.
- **Raw sockets** for ping and tools: a capability to send any packet is a capability to forge
  any address; `ping` is a call of its own instead.
- **Apps doing their own DNS**: decision 6.
- **Kernel-level packet filtering** (a firewall): with nothing listening unless granted, there is
  nothing for a firewall to protect in M8; rules for servers come with M14.

## Open questions

- **How fast loss recovery is on real paths** has only been measured in the simulation
  (`stack/tcp/tests/speed_tests.rs`). RACK's per-segment times (RFC 8985) would find losses sooner,
  for some tens of kilobytes a busy connection.
- Smaller things the stack's review left ("Changes", 25 December 2026): a new connection that reuses a
  port in TIME-WAIT waits about a second (RFC 6191 would let it in); segments made small after two
  timeouts stay small for the connection's life; an app can't turn off Nagle's algorithm; a UDP
  app isn't told of "port unreachable"; MLD says nothing when a group is left; RFC 4191's router
  preferences are ignored; a lease of under a minute is used for a minute.
- Names that lead to addresses on this machine or network (DNS rebinding) are answered as they are,
  and questions don't mix capitals to be harder to forge ("0x20").
- A network where every DNS answer takes more than two seconds never resolves a name, if it has
  more than one DNS server: each try gives up the one before. (A satellite link might.)
- Multicast DNS and service discovery (`.local` names, printers, M12's printing).
- DNSSEC validation; DNS over TLS or HTTPS as a choice (after note 0039).
- DHCPv6, if a network needs it.
- Fixed addresses and firewall rules for servers (M14).
- Writing the time back to the battery clock.
- Several threads, by connection (section 9), if Roxy's measurement says so.

## Changes

- 30 December 2026 (M8 stage 11): **the desktop's Terminal has the network too** (Chris agreed; section 5).
  Only the text shell's manifest asked for it, so `fetch`, `ping` and `lookup` were refused on the desktop,
  though Roxy's visit 2 and the desktop boot's steps (note 0043) counted on them there. Nothing noticed until
  the soak test: no desktop boot had typed them. Its shell's thread has 512 KiB of stack now, as the text shell has,
  since TLS alone uses up to 96 KiB in a debug build and a thread's usual stack is 128.
- 27 December 2026 (M8 stage 11, found by the soak test): **when the network service goes, the sandbox
  manager revokes the grants it had given**, instead of only forgetting them, and keeps nothing of the old
  service itself. An app that wasn't using the network held its dead grant until it next did, and the
  sandbox manager kept a copy of the old `pbr.network.control` for its watch; either kept the dead
  service's whole budget (64 MiB, note 0006, section 9) from being given back until the session ended.
  An app sees no difference: a revoked grant already means "ask again". The shell self-test checks it.
- 27 December 2026 (M8 stage 11, **the capability review**): read and found right: who may call
  `pbr.network.control`, `network_again` and the users service's `network_control`; the manifest's and
  the rules' `network` and `listen` (nothing is granted that the manifest didn't ask for, and a denial
  takes every port); the rings' check that their memory is an original (closing a capability can make its
  copies originals, but then none of them can revoke or unmap another's); and the machine's secret for
  its stable addresses.

- 25 December 2026 (M8, the stack's own review, **round 3**, one session on round 2's fixes): the
  kernel and the service came out clean, and TCP's recovery stood up to 30,000 lives with a lying
  receiver. Six faults, fixed: a pause of two round trips on a clean path was taken for a loss (a
  probe that carries new data says nothing of the kind); a recovery begun by one large
  acknowledgement wasn't paced; a late segment from an end without timestamps had the window sent
  again; a lost acknowledgement counted as lost data (D-SACK, RFC 2883, now read); a UDP server
  remembered only its first 256 clients' addresses; and with two routers a first datagram could go
  through the wrong one. No further round is planned: these last fixes are tested, not reviewed.

- 25 December 2026 (M8, the stack's own review, **round 2**, two sessions on round 1's fixes):
  - **Round 1 had made some clean paths slower**: the tests had no path with a speed and a queue, so
    nothing measured it. The reviewer's table of sixteen such paths is now `speed_tests.rs`. TCP's
    loss recovery was reworked against it: RFC 6675's pipe with everything sent before what arrived
    counted as lost, paced by what arrives (RFC 6937), the window put back when a loss was only
    reordering (RFC 4015), a probe for a lost end after two round trips instead of a second
    (RFC 8985's), and lost retransmissions noticed. On the paths that lose nothing themselves, 10 MB
    over 100 Mbit and 10 ms takes 1.0 s (2.6 s before the review, 0.8 s being ideal), and 20 MB over
    a gigabit 0.3 s (3.4 s). On long paths with random loss it is slower than before the review (2
    MB at 300 ms with 1% loss: 23 s, not 9), because it used to send more than the rules allow.
  - **A connection we open** doesn't finish its handshake until whoever asked has heard that it is
    open: several tried at once (RFC 8305) share the app's rings, and two servers' first words could
    mix in them. **Connections have owners**, so that those an app had closed a moment before its
    network was taken away stop too, and count among its 256.
  - **A UDP socket** goes on from the address each exchange began at. A service with a published
    IPv6 address answered from the day's temporary one, and by the first card for a question to the
    second.
  - **With two IPv6 routers**, each gets what is sent from the prefix it announced (RFC 8028), and a
    private address (`fd..`) is no longer chosen for the internet. Four temporary addresses a prefix,
    since three was one too few now and then. The MTU in DHCP's option 26 is used.
  - Looping frames back takes turns with everything else; router solicitations go on, ever more
    rarely (RFC 7559); eight DNS servers from routers, not four.
  - Weeks of ordinary networks are simulated with the tests (`stack/world_tests.rs`).

- 25 December 2026 (M8, **the stack's own review**, round 1, four sessions with nothing to do but
  break it): about ninety findings, nearly all with a test that failed before. What mattered most:
  - **With nobody attacking.** IPv6 connections stalled when the day's temporary address was
    replaced, and a machine with one never answered at its stable address: a connection now goes
    on from the address it has. DHCP never recovered once the card had made itself a 169.254
    address (a power cut, with the router slower to start). A connection whose receiver shut
    its window with data on its way died after five minutes. After exactly 4 GiB a connection
    could put every later byte one place out. A home router that ignores questions about IPv6
    made every lookup take 11 seconds. An app that had read everything often wasn't told the
    other end had finished.
  - **From an app.** Taking the network back let a connection go on sending for as long as the app
    kept its ring full, and never took effect at all on an app that rang its doorbell without pause
    (note 0008, Changes). 64 MiB of unread datagrams ended the service. Two apps without `listen`
    could talk over loopback, and a `local` app could ask the router's DNS server anything.
  - **From the network.** A hundred pings a second from made-up neighbours cut the machine off; one
    advertisement shut out the real router for good, or left the service spinning; sixty-four
    small fragments stopped all reassembly; "packet too big" was believed about anything;
    quick connections filled the table with TIME-WAIT; what one connection's challenge ACKs did
    showed on another (CVE-2016-5696).
  - **Congestion control** follows RFC 6675 with SACK, grows only while the window is what holds a
    connection back, cuts from what was on its way, and starts again gently after a pause.
  - A simulation of whole connections over bad paths runs with the tests (60 of them; 1,500 by
    hand). It found the shut window between two honest stacks.

- 25 December 2026 (M8 stage 8b, the review of note 0039's work, which reached here): **three
  faults in the stack, fixed.**
  - **One router advertisement could make IPv6 addresses without end.** A temporary address's
    successor is made five seconds before it is wanted; under a prefix with five seconds left,
    the successor was due for one of its own at once, and so on, with the service never
    sleeping. Anyone on the network could send that, and a router that merely went away did the
    same. None is made now that would be due for replacing at once (RFC 8981, section 3.4), and a
    card has at most 64 addresses.
  - **A DNS server could hold a lookup for ever and open connections without limit**, by saying
    "too long, ask over TCP" again and again. It is asked over TCP once.
  - **The service spun** while one half of a DNS answer (the IPv4 or the IPv6 addresses) was
    awaited after the other had come.
  - A link that goes down, and a DNS server a router adds or drops, now say `AddressesChanged`.
  - The clock's part of the network service is `lib/net`'s `Timekeeper` (note 0039, section 7).
- 18 December 2026 (stage 7, Chris chose this): **after the network service restarts, apps ask
  for the network again.** Section 1 says apps reconnect, but an app's `pbr.network` capability
  dies with the service that served it, and so does the sandbox manager's
  `pbr.network.control`, so nothing could. Now:
  - An app granted the network also gets, at start-up role 1007, a `pbr.sandbox` capability of
    a kind of its own, badged with the app's number, that may make one call: `network_again`
    (`@16`), which answers a fresh `pbr.network` capability for the app's grant. If the grant
    the sandbox manager keeps is still alive, the answer is another copy of it; if it died with
    the service, a new grant is made at the same level and ports. A grant taken back with
    `revoke APP network` stays taken back (`NotAllowed`), and with no network service running
    the answer is `NotRunning`, a new `SandboxError`. `lib/socket`'s `Network` holds both
    capabilities and asks again by itself, once, when a call fails because the service has gone.
  - The sandbox manager gets, at start-up role 1011, a `pbr.users` capability of a kind of its
    own that may only call `network_control` (`@17`), which looks the network service up afresh
    (the supervisor's `lookup` is the only way to find a service, and is answered only to the
    users service), gives it the machine's secret, and answers it. The sandbox manager watches
    the service's endpoint (a receiver watch, note 0019) and, when the service goes, asks at
    once and then after 0.25, 0.5, 1, 2, 4 and every 8 seconds until it has a new one: the
    supervisor has no way to say when a service is back, so this is the one place that waits by
    asking. Each answer hands over the secret, so a restarted service has it within seconds,
    whether or not an app wants the network.
  - The shell self-test crashes the network service once the shell is running: the shell's
    grant is then from a service that has gone, and its `net`, `lookup`, `ping` and `fetch`
    must still answer.
- 17 December 2026 (stage 7, the shell's commands and the permissions viewer): what each needed.
  - **`net`** reads `pbr.sysinfo`'s new `network` call (the cards, the machine's addresses and
    routes, the DNS servers), which the users service answers from a new
    `pbr.network.control` call, `status`. Routes are reported as the stack uses them: each
    address's prefix straight out of its card, and a default route through each router.
  - **`fetch`** already named the shell's system summary (M6), so **`fetch URL`** with a URL
    fetches the page and plain `fetch` stays the summary. It sends HTTP/1.0 with
    `Connection: close`, shows the status and a few headers, the body if it is short text, and
    how much came how fast. `https://` is refused until TLS exists. **`ping HOST [COUNT]`**
    sends four requests a second apart unless told how many (at most 100).
  - **The permissions viewer** gets each app's grant from a new `pbr.sandbox` call, `network`:
    its level, why (manifest or rule), its listen ports and how many sockets it has open. For
    the count, `pbr.network.control`'s `grant` answers the grant's number too, and a new call,
    `sockets`, counts a grant's sockets. **Taking the network back** is `revoke(app,
    "network")`: no path in a tree can be `network`, since paths start with `/`. The shell's
    `grants APP` ends with the same line, and `revoke APP network` takes it back.
  - **The stable-address secret** is read by the users service, which keeps the system volume:
    `System/network/secret`, 32 bytes, made from the kernel's random numbers the first time. It
    gives it to the network service through a new `pbr.network.control` call, `set_secret`,
    each time it finds the service (at each session's start, so a restarted service has it
    too). The service starts with a random secret, since its cards come up before the system
    volume can be read; when the saved one arrives, each card with a link makes its IPv6
    addresses again, as if its link had gone down and come back, seconds after the start and
    before anything is connected over them. Without a system volume the random one stays.
  - The shell self-test types `net`, `lookup`, `ping`, `fetch`, `grants shell` and `revoke shell
    network` into the sandboxed shell, over loopback so that every configuration answers alike:
    the check through a sandboxed app that the testing plan asks for.

- 17 December 2026 (stage 7, building `services/net`): four things learned in building the
  service.
  - **Rings in the app's memory, safely.** Revoking memory unmaps it everywhere (note 0006), so
    an app that kept its capability for the rings could unmap them from under the service and
    crash it (the reason note 0022 refused app-made window buffers). So the app **moves** its
    original capability for the memory (having mapped it first), and the service checks that
    what it got is an original: no capability above it in the derivation tree, so nobody else can
    revoke it. Kernel interface 1.7 gains that answer: `handle_info` (call 13) sets bit 32 of its
    second result for an original. The memory is still the app's, charged to its budget, as
    decision 7 wants. The service sets the two rings up, and the app uses them once `connect` or
    `accept` has answered.
  - **The service makes the grants.** A watched badge can only be minted by whoever receives on
    the endpoint (note 0013), so the sandbox manager can't badge `pbr.network` itself. A new
    interface, `pbr.network.control`, has `grant(level, ports) -> network`: the users service
    looks it up from the supervisor as `network` and hands it to each sandbox manager, which
    asks for each app's grant, keeps the capability, and gives the app a copy. Taking it back is
    revoking the kept one. The self-test holds it too.
  - **Where grants go.** The users service gives each sandbox manager `pbr.network.control` at
    its role 1010, looked up afresh for each session; an app granted the network finds its
    `pbr.network` at role 1006 (note 0024, section 10). Like a place, `network` and each `listen`
    port are a system app's for the asking unless a rule says `deny APP network`, and another
    app's only by `allow APP network local|internet` (at most at that level) and `allow APP
    listen PORT`. Stopping an app revokes its grant at once, as its windows are.
  - **Sockets are derived capabilities** (note 0013, section 2): each socket an app opens is a
    child of the capability it was opened through (a connection accepted, of its listener), with
    a watched badge. Revoking a grant takes every socket made under it, in the kernel; the
    service hears each one go and closes it.
  - **Doorbells into one thread** (section 9). An endpoint has one bound notification, so: each
    card has a small thread of its own that waits for the driver's doorbell and makes the calls
    to the driver (`link`, `set_multicast`), so a driver that stops answering can never stop
    the stack, and wakes the main thread. The thread waits on the card's own doorbell, which the
    driver now hands over with the right to signal it too: the main thread rings it with
    requests, and the kernel when the driver goes (`endpoint_watch_receiver`, note 0019). Every socket's `to_service` doorbell is that same bound
    notification (each grant through its own copy, revoked with it); the bit an app rings is its
    socket's number modulo 60, and the main thread looks at the rings of the sockets under the
    bits rung. An app ringing other bits only makes the service look at rings with nothing new.
  - **The rings' memory** is `2 × (C + 4096)` bytes rather than a power of two: a ring's data
    must be a power of two in size, and its header comes before it, so halves of a power of two
    would each hold a ring of only a quarter of the memory.

- 16 December 2026 (stage 7, kernel interface 1.7 built): how section 8's clock works in detail.
  The system data page holds the wall clock in full from offset 32: a sequence number (odd while
  the kernel rewrites the rest), the wall time at a moment of the monotonic clock, that moment,
  the slew's rate in parts per million, when the slew ends, and how many times the clock has
  stepped. Programs read it under the sequence number and add the monotonic clock's progress,
  plus the slew's share while it lasts; offset 24 is still kept as a start time for programs
  built before 1.7. A slew runs the clock 500 parts per million fast or slow until the offset is
  made up, and is refused above half a second (the network service steps anything larger); a
  step before 1970 is refused. The clock-change notification is **call 6, `clock_watch`
  (notification, bits)**, which any program may make (watching the clock needs no right): at
  most 64 watchers, held weakly so a program that has gone drops out, each signalled when the
  clock steps.

- 16 December 2026 (stage 7, building `lib/net`): the stack's tables are **ordered maps**
  (`BTreeMap`) rather than hash tables keyed with a secret (section 7 and decision 8). Both stop
  a flood of chosen addresses from slowing lookups; an ordered map does it with no secret, its
  worst case being its usual one. Keyed hashes remain where the RFCs call for them: TCP's first
  sequence numbers and SYN cookies (RFC 6528, RFC 4987) and IPv6's stable addresses (RFC 7217),
  from SHA-256. Frames waiting for a neighbour's address are bounded per neighbour (64) and per
  card (256 KiB), enough for a large datagram's fragments.

- 8 December 2026: accepted by Chris from its key decisions.
- 8 December 2026: first draft.

# lib/net: the network protocols

The protocols of PrettyBigRock's network stack ([note 0038](../../docs/design/0038-network-stack.md)),
with no I/O: given frames and the time, they answer frames to send and events. The network
service (`services/net`) does the moving. Everything here runs on the host in tests, and is fuzzed
(`fuzz/fuzz_targets/net_parsers.rs`, `net_stack.rs`).

The RFCs are followed strictly (decision 2): every "must" is kept, anything malformed is dropped
and counted. Below, for each protocol, what is built, and each "should" (or optional part) we
don't follow, with the reason.

## The protocols

| Protocol | RFCs | Built | "Should"s not followed, and why |
|---|---|---|---|
| Ethernet | IEEE 802.3, 894, 2464 | Types IPv4, ARP, IPv6; frames padded to 60 bytes | VLAN-tagged frames are dropped: no VLANs in M8 |
| ARP | 826, 5227 | Neighbour cache on RFC 4861's states; RFC 5227's probes and announcements before a DHCP address is used; defending an address once, then giving it up | RFC 826 adds the sender of a request for us to the cache; we only update entries we made, so a flood of made-up senders can't fill it (note 0038, section 2) |
| IPv4 | 791, 1122, 6864, 8900 | Header and options checked; reassembly within note 0038's limits; fragmentation on sending; strong host model; path MTU from ICMP, never below 552 | Overlapping fragments abandon the whole packet (RFC 1122 allows either; overlaps are how fragment attacks work). Source routing is always refused. A unicast packet in a broadcast frame is dropped (RFC 1122, section 3.3.6) |
| IPv4 link-local | 3927 | After ten seconds without DHCP: a probed, announced and defended address in 169.254/16; broadcast ARP | Only one IPv4 address a card: a DHCP lease replaces the link-local address rather than both being kept (section 1.9 allows either) |
| ICMP | 792, 1122, 1191, 4821, 4884 | Echo (answered at most 100 a second, never to broadcast); errors at most 10 a second, never about errors, later fragments or groups; errors received checked against our own address (RFC 5927) | Redirects, timestamps, information and address-mask requests are refused: hosts don't need them, and redirects let anyone on the network reroute us. RFC 4884's extensions aren't read. RFC 4821's full probing isn't done: TCP detects black holes instead (see TCP) |
| IPv6 | 8200, 4291, 6724, 7217, 8981 | Extension headers walked (at most 8) with their option action bits and parameter problems; routing headers with segments left refused (RFC 5095); reassembly and fragmentation; source selection by RFC 6724's rules for one card | Jumbograms (RFC 2675) aren't taken. RFC 6724's policy table and destination ordering are reduced to: IPv6 first when it reaches beyond the link |
| ICMPv6, ND | 4443, 4861, 4862, 5942, 8106, 3810 | Neighbour discovery with every check of 6.1 and 7.1; SLAAC with RFC 7217 stable and RFC 8981 temporary addresses, duplicate address detection, the two-hour rule; router advertisements' MTU, hop limit, reachable time and DNS servers; MLDv2 reports | Redirects are ignored (RFC 4861 lets hosts ignore them; they can reroute traffic). Neighbour solicitations don't make cache entries for their senders (7.2.3 says they should), as for ARP. The RetransTimer from advertisements isn't used: one second always. DNSSL (search domains) isn't used |
| UDP | 768, 8085 | Checksums always checked (zero allowed over IPv4 only); random dynamic ports (RFC 6056); bounded queues; port unreachable | — |
| TCP | 9293, 7323, 2018, 6298, 5681, 6582, 9438, 6528, 5961, 4987, 6691 | The whole state machine; window scaling, timestamps with PAWS, SACK; RFC 6298's timer; CUBIC with its Reno-friendly region; SACK-guided NewReno recovery; challenge ACKs; keyed first sequence numbers; SYN cookies; Nagle and both sides of silly window avoidance; window probes; black-hole detection (a full-size segment lost twice falls back to a 1024-byte path, 1280 for IPv6) | TIME-WAIT is a minute, not four (with timestamps, RFC 6191's reasoning). The urgent pointer is ignored (RFC 6093). Keep-alives aren't sent (RFC 1122 makes them optional and off by default). Data in a SYN isn't taken (the other end sends it again). RFC 6675's full SACK recovery is reduced to NewReno filling SACK's holes. ECN and RACK come later |
| DHCPv4 | 2131, 2132, 3442, 4361, 7844 | Every state of the client; renewing at T1, rebinding at T2; INIT-REBOOT; classless routes (only their default route is used); option overload and split options; RFC 7844's anonymity profile | The first DISCOVER isn't delayed by one to ten seconds (RFC 2131, 4.4.1): a machine with one card gains nothing by waiting. RELEASE isn't sent when stopping. Routes other than the default one in option 121 are ignored |
| DNS | 1034, 1035, 3596, 5452, 6891, 7766, 2308, 8020, 9520 | The message format with strict compression; a stub resolver: A and AAAA at once, random ports and IDs, the bailiwick rule, a cache of 4096 names, negative caching, failures for five seconds, TCP after truncation, asking again without EDNS | Search domains aren't appended. DNSSEC and encrypted DNS are open questions (note 0038) |
| Happy Eyeballs | 8305 | The resolver interleaves the families | The connection racing itself is the service's (`services/net`) |
| NTP | 5905, 4330 | A client with the data-minimisation request, the clock filter's least-delay sample, slews under 128 ms, steps only when three servers agree, kiss-of-death codes | RFC 5905's full selection and clustering algorithms are reduced to the median and the agreeing group, as note 0038 says. NTS comes with note 0039 |

## Limits (note 0038, section 7)

| What | Limit | Where |
|---|---|---|
| UDP sockets, TCP connections | 16,384 each | `stack/udp.rs`, `stack/tcp/mod.rs` |
| Half-open TCP connections | 1024, then SYN cookies | `stack/tcp/mod.rs` |
| Connections waiting to be accepted | 64 a listener | `stack/tcp/mod.rs` |
| Fragments being reassembled | 64 packets, 256 KiB held, 30 s; 16 and 128 KiB from one sender; 128 pieces a packet | `stack/reassembly.rs` |
| Neighbour caches | 256 a card, 64 of them only to answer; 64 frames a neighbour and 256 KiB a card waiting | `stack/neighbour.rs` |
| Lookups, pings, unread datagrams an app | 32, 8, 4 MiB | `dns.rs`, `stack/icmp.rs`, `stack/udp.rs` |
| SACK pieces remembered | 128 a connection | `stack/tcp/conn.rs` |
| Out-of-order TCP data | 32 pieces a connection, in the app's own ring | `stack/tcp/conn.rs` |
| DNS cache | 4096 names | `dns.rs` |
| ICMP errors, echo replies, TCP resets; challenge ACKs | 10, 100 and 100 a second; 2 a second a connection | `stack/icmp.rs`, `stack/tcp/mod.rs` |
| Prefixes, routers, DNS servers from routers | 16, 8 and 8 a card | `stack/slaac.rs` |
| Path MTUs remembered | 256, ten minutes each | `stack/ip.rs` |
| Frames waiting to be sent | 4096, 8 MiB | `stack/mod.rs` |

Each limit reached is counted, and reported once as `Event::Limit`.

## Tests

- `cargo test -p pbr-net`: each format against its RFC's rules, two stacks on a simulated wire
  that loses, duplicates and reorders, every limit reached, and the cross-check against
  `tools/testnet.py` (`tests/testnet.rs`), which needs `python3`.
- `PBR_FUZZ_ONLY=net_ cargo xtask fuzz`: the two fuzzers.

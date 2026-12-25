#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
"""testnet: a stand-in home router for PrettyBigRock's network tests (note 0043, section 2).

It plays everything a machine on a small home network expects to find: answers to ARP and
IPv6 neighbour discovery, DHCP addresses, IPv6 router advertisements (with the DNS server in
them), DNS for the zone `test.pbr`, NTP with a time the test chooses, ping, and a web server
with pages of known content. Nothing it does reaches any other network: it is a program
reading and writing Ethernet frames, with no route anywhere.

It is written from the RFCs, independently of PrettyBigRock's own `lib/net`, using only
Python's standard library like every tool here, so that each checks the other.

Frames come and go one of two ways:

  testnet.py --stream PATH     a Unix socket QEMU connects to, carrying whole Ethernet frames,
                               each after its length as 4 bytes, big-endian:
                               -netdev stream,id=net0,server=off,addr.type=unix,addr.path=PATH
  testnet.py --raw IFACE       a real Ethernet port, through Linux's packet sockets (needs root)

Other options: --no-ipv4 or --no-ipv6 (a network with only one of them), --lease SECONDS
(DHCP's lease time, 3600 by default), --ntp-offset SECONDS (how far NTP's time is from this
computer's), --ra-interval SECONDS (how often routers are announced unasked, 60 by default),
--ntp-servers N (how many IPv4 addresses answer NTP, 1 to 3, 3 by default), --pcap FILE
(every frame both ways, for tcpdump or Wireshark to read).

The network (fixed, so tests can name what they expect):

  router        02:50:42:52:00:01, 192.168.77.1, fd77::1 and fe80::50:42ff:fe52:1
  DHCP          192.168.77.100 to .199, one a machine; mask /24; router and DNS .1;
                NTP .1, .2 and .3 (with --ntp-servers 3)
  IPv6          prefix fd77::/64 announced for SLAAC; DNS server fd77::1 (RFC 8106)
  DNS           test.pbr: router, www and ntp (both families), v4 (IPv4 only), v6 (IPv6
                only), alias (a CNAME for www), many (40 addresses, too many for 512 bytes);
                any other name in test.pbr doesn't exist; names outside it are refused
  NTP           port 123, stratum 1, this computer's clock plus --ntp-offset. PrettyBigRock steps its clock only when three servers agree (note 0038, section 8), so .2
                and .3 answer NTP too (and ARP, and nothing else): three servers that are
                really one clock, enough to show a wrong clock being stepped right
  NTS           (RFC 8915) keys on TCP port 4460, with the same certificate as port 443, for
                www.test.pbr (whose time is on port 123) and test.pbr (whose keys name
                router.test.pbr, port 4123, as some real servers name another machine)
  TCP           80 (HTTP: /, /hello.txt, /1mb, /10mb), 443 (the same over TLS 1.3, with the test
                certificate in tests/data/tls, which only the self-test trusts; left out when
                the files aren't there), 53 (DNS over TCP), 7 (echo)

The big pages are lines of 16 bytes, each its own offset in hexadecimal, so a byte out of
place shows where it went wrong.

On PItato (a Raspberry Pi 5 whose Ethernet port is joined to Roxy by a cable), so that Linux
itself stays off that port and testnet.py is the only thing there:

  sudo nmcli device set eth0 managed no         NetworkManager leaves eth0 alone
  sudo ip addr flush dev eth0
  sudo sysctl -w net.ipv6.conf.eth0.disable_ipv6=1
  sudo ethtool -K eth0 gro off lro off          frames arrive as sent, not joined together
  sudo ip link set eth0 up
  sudo python3 tools/testnet.py --raw eth0

Hostile mode (--hostile; note 0043, section 2) is a list of named attacks the machine under
test asks for, so that it can check afterwards that it still works: a UDP datagram to the
router's port 7777, "attack NAME PORT [ARG]", is carried out against the address it came from,
and answered "done NAME" from port 7777 to the port it came from, once the attack is over.
Datagrams an attack means to be delivered (or not) go to PORT, before the answer, so the
machine knows exactly what got through. Without --hostile, port 7777 is closed like any other.
The attacks (each says what the machine must do):

  hello         nothing: for finding out whether hostile mode is on
  checksums     UDP, IPv4 header, ICMP and TCP checksums wrong: nothing is delivered
  fragments     a datagram in three fragments out of order, which must arrive whole; one
                whose fragments overlap, and one reaching past 64 KiB, which must not arrive
  flood         thousands of pings, datagrams to a closed port, and ARP or neighbour
                solicitations from made-up machines: the machine must still answer after
  reset ARG     forged resets (one outside the window, one inside it but not exactly next),
                a SYN, data outside the window and an acknowledgement of bytes never sent,
                into the machine's TCP connection to the echo port from its port ARG: the
                connection must carry on (RFC 5961)
  ra            router advertisements that must be ignored: hop limit below 255, from an
                address that isn't link-local, a bad checksum, a preferred lifetime longer
                than the valid one, a prefix that isn't 64 bits; none of their prefixes,
                2001:db8:bad:N::/64, may become an address
  dns           until the program ends, each question about slow.test.pbr gets four forged
                answers first (wrong ID; from the wrong port; about another name; from another
                address), all saying 6.6.6.6 or 2001:db8:bad::6, and the true one 0.3 s later
"""

import argparse
import hashlib
import hmac
import os
import random
import selectors
import signal
import socket
import ssl
import struct
import sys
import tempfile
import time

# ------------------------------------------------------------------------------------------
# The network's fixed plan.

ROUTER_MAC = bytes.fromhex("025042520001")
BROADCAST_MAC = b"\xff" * 6

NET4 = bytes([192, 168, 77, 0])
ROUTER4 = bytes([192, 168, 77, 1])
MASK4 = bytes([255, 255, 255, 0])
SUBNET_BROADCAST4 = bytes([192, 168, 77, 255])
BROADCAST4 = b"\xff" * 4
ZERO4 = b"\0" * 4
POOL = range(100, 200)

PREFIX6 = socket.inet_pton(socket.AF_INET6, "fd77::")
ROUTER6 = socket.inet_pton(socket.AF_INET6, "fd77::1")
# The link-local address made from the router's hardware address (RFC 4291, appendix A):
# the first byte's "universal/local" bit flipped, and ff:fe in the middle.
ROUTER_LL = socket.inet_pton(socket.AF_INET6, "fe80::50:42ff:fe52:1")
UNSPECIFIED6 = b"\0" * 16
ALL_NODES = socket.inet_pton(socket.AF_INET6, "ff02::1")
ALL_ROUTERS = socket.inet_pton(socket.AF_INET6, "ff02::2")

DOMAIN = "test.pbr"
MTU = 1500
MAX_FRAME = 14 + MTU

ETH_ARP, ETH_IPV4, ETH_IPV6 = 0x0806, 0x0800, 0x86DD
PROTO_ICMP, PROTO_TCP, PROTO_UDP, PROTO_ICMP6 = 1, 6, 17, 58


def solicited_node(addr):
    """The multicast group a neighbour solicitation for `addr` is sent to (RFC 4291 2.7.1)."""
    return socket.inet_pton(socket.AF_INET6, "ff02::1:ff00:0")[:13] + addr[13:]


def multicast_mac6(addr):
    """The Ethernet address an IPv6 multicast group is sent to (RFC 2464, section 7)."""
    return b"\x33\x33" + addr[12:16]


def text4(a):
    return socket.inet_ntop(socket.AF_INET, a)


def text6(a):
    return socket.inet_ntop(socket.AF_INET6, a)


def text_ip(a):
    return text4(a) if len(a) == 4 else text6(a)


def checksum(data):
    """The Internet checksum (RFC 1071): the ones' complement of the ones' complement sum of
    the data as 16-bit words. Over data that already holds a correct checksum it gives 0."""
    if len(data) % 2:
        data = bytes(data) + b"\0"
    total = sum(struct.unpack("!%dH" % (len(data) // 2), data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def pseudo_header(src, dst, proto, length):
    """What UDP, TCP and ICMPv6 checksums cover besides their own bytes (RFC 768, 8200 8.1)."""
    if len(src) == 4:
        return src + dst + struct.pack("!BBH", 0, proto, length)
    return src + dst + struct.pack("!I3xB", length, proto)


def big_page(size):
    """The bytes of /1mb and /10mb: lines of 16 bytes, each its own offset in hexadecimal."""
    return b"".join(b"%015x\n" % off for off in range(0, size, 16))[:size]


PAGES = {
    b"/": (b"text/html; charset=utf-8",
           b"<!doctype html>\n<html><head><title>PrettyBigRock test network</title></head>\n"
           b"<body><h1>PrettyBigRock test network</h1>\n"
           b"<p>This page came from tools/testnet.py.</p></body></html>\n"),
    b"/hello.txt": (b"text/plain; charset=utf-8", b"Hello from the test network.\n"),
    b"/1mb": (b"text/plain", None),
    b"/10mb": (b"text/plain", None),
}
PAGE_SIZES = {b"/1mb": 1 << 20, b"/10mb": 10 << 20}
REDIRECTS = {b"/moved": b"/1mb"}  # answered with 302 and this Location


# ------------------------------------------------------------------------------------------
# DNS (RFC 1034, 1035, 2308, 3596, 6891).

T_A, T_NS, T_CNAME, T_SOA, T_AAAA, T_OPT, T_ANY = 1, 2, 5, 6, 28, 41, 255
CLASS_IN = 1
NOERROR, FORMERR, SERVFAIL, NXDOMAIN, NOTIMP, REFUSED = 0, 1, 2, 3, 4, 5
BADVERS = 16
TTL = 300
NEGATIVE_TTL = 60
EDNS_SIZE = 1232  # the size the DNS community agreed is safe from fragmentation (2020)
TYPE_NAMES = {T_A: "A", T_NS: "NS", T_CNAME: "CNAME", T_SOA: "SOA", T_AAAA: "AAAA",
              T_ANY: "ANY"}
RCODE_NAMES = {0: "NOERROR", 1: "FORMERR", 2: "SERVFAIL", 3: "NXDOMAIN", 4: "NOTIMP",
               5: "REFUSED", 16: "BADVERS"}


def labels_of(name):
    return [part.encode("ascii") for part in name.split(".") if part]


def make_zone(ipv4, ipv6):
    """name (lower case, no final dot) -> [(type, data)], where data is bytes for A and AAAA,
    a list of labels for NS and CNAME, and a tuple for SOA."""
    zone = {}

    def add(name, rtype, data):
        zone.setdefault(name, []).append((rtype, data))

    for host in ("", "router.", "www.", "ntp.", "slow."):
        if ipv4:
            add(host + DOMAIN, T_A, ROUTER4)
        if ipv6:
            add(host + DOMAIN, T_AAAA, ROUTER6)
    if ipv4:
        add("v4." + DOMAIN, T_A, ROUTER4)
        for i in range(40):
            add("many." + DOMAIN, T_A, bytes([192, 168, 77, 10 + i]))
    if ipv6:
        add("v6." + DOMAIN, T_AAAA, ROUTER6)
        if not ipv4:
            for i in range(40):
                add("many." + DOMAIN, T_AAAA, PREFIX6[:14] + bytes([0x10, i]))
    add("alias." + DOMAIN, T_CNAME, labels_of("www." + DOMAIN))
    add(DOMAIN, T_NS, labels_of("router." + DOMAIN))
    add(DOMAIN, T_SOA, (labels_of("router." + DOMAIN), labels_of("hostmaster." + DOMAIN),
                        2026121501, 3600, 600, 86400, NEGATIVE_TTL))
    return zone


class DnsWriter:
    """Builds a DNS message, compressing names (RFC 1035, 4.1.4): a name whose ending was
    written before points back at it."""

    def __init__(self):
        self.buf = bytearray()
        self.seen = {}

    def name(self, labels):
        for i in range(len(labels)):
            key = b".".join(labels[i:]).lower()
            if key in self.seen:
                self.buf += struct.pack("!H", 0xC000 | self.seen[key])
                return
            if len(self.buf) < 0x3FFF:
                self.seen[key] = len(self.buf)
            self.buf += bytes([len(labels[i])]) + labels[i]
        self.buf.append(0)

    def record(self, owner, rtype, ttl, data):
        self.name(owner)
        self.buf += struct.pack("!HHI", rtype, CLASS_IN, ttl)
        at = len(self.buf)
        self.buf += b"\0\0"
        if rtype in (T_A, T_AAAA):
            self.buf += data
        elif rtype in (T_NS, T_CNAME):
            self.name(data)
        elif rtype == T_SOA:
            mname, rname, serial, refresh, retry, expire, minimum = data
            self.name(mname)
            self.name(rname)
            self.buf += struct.pack("!IIIII", serial, refresh, retry, expire, minimum)
        struct.pack_into("!H", self.buf, at, len(self.buf) - at - 2)


def read_name(msg, at):
    """A name at `at` of a query: (labels, offset after it), or None if it's malformed.
    Queries have no reason to compress, so a pointer is refused rather than followed."""
    labels, total = [], 0
    while True:
        if at >= len(msg):
            return None
        n = msg[at]
        if n == 0:
            return labels, at + 1
        if n > 63 or at + 1 + n > len(msg):
            return None
        total += n + 1
        if total > 254:
            return None
        labels.append(bytes(msg[at + 1:at + 1 + n]))
        at += 1 + n


def dns_answer(zone, query, limit):
    """The answer to a DNS query, at most `limit` bytes (None: no limit, for TCP), and a line
    saying what it was; (None, reason) if it gets no answer at all."""
    if len(query) < 12:
        return None, "a DNS message shorter than its header"
    ident, flags, qdcount, ancount, nscount, arcount = struct.unpack("!6H", query[:12])
    if flags & 0x8000:
        return None, "a DNS answer sent to the server"
    opcode = (flags >> 11) & 15
    rd = flags & 0x0100

    def reply(rcode, question=None, answers=(), authority=(), edns=None, tc=False):
        w = DnsWriter()
        top = 0x8000 | (opcode << 11) | 0x0400 | rd | 0x0080 | (rcode & 15)
        if tc:
            top |= 0x0200
        if rcode in (FORMERR, NOTIMP, REFUSED):
            top &= ~0x0400  # not authoritative for what it refused
        w.buf += struct.pack("!6H", ident, top, 1 if question else 0, len(answers),
                             len(authority), 1 if edns is not None else 0)
        if question:
            w.name(question[0])
            w.buf += struct.pack("!HH", question[1], question[2])
        for rr in answers:
            w.record(*rr)
        for rr in authority:
            w.record(*rr)
        if edns is not None:
            # The OPT pseudo-record (RFC 6891): our UDP size in its class, and the upper
            # eight bits of the result code in its TTL.
            w.buf += b"\0" + struct.pack("!HHIH", T_OPT, EDNS_SIZE, (rcode >> 4) << 24, 0)
        return bytes(w.buf)

    parsed = read_name(query, 12)
    if parsed is None or parsed[1] + 4 > len(query):
        return reply(FORMERR), "a DNS question that couldn't be read"
    qlabels, at = parsed
    qtype, qclass = struct.unpack("!HH", query[at:at + 4])
    at += 4
    question = (qlabels, qtype, qclass)
    qname = b".".join(qlabels).decode("latin-1").lower()
    said = "%s %s" % (qname or ".", TYPE_NAMES.get(qtype, str(qtype)))
    if opcode != 0:
        return reply(NOTIMP), said + ": NOTIMP (opcode %d)" % opcode
    if qdcount != 1 or ancount or nscount:
        return reply(FORMERR, question), said + ": FORMERR (sections)"

    # The additional section may hold one OPT record, EDNS (RFC 6891).
    edns_size, edns_version, opts = None, 0, 0
    for _ in range(arcount):
        rr = read_name(query, at)
        if rr is None or rr[1] + 10 > len(query):
            return reply(FORMERR, question), said + ": FORMERR (additional)"
        rlabels, at = rr
        rtype, rclass, rttl, rdlen = struct.unpack("!HHIH", query[at:at + 10])
        at += 10 + rdlen
        if at > len(query):
            return reply(FORMERR, question), said + ": FORMERR (additional)"
        if rtype == T_OPT:
            opts += 1
            if rlabels or opts > 1:
                return reply(FORMERR, question), said + ": FORMERR (OPT)"
            edns_size, edns_version = max(512, rclass), (rttl >> 16) & 0xFF
    if at != len(query):
        return reply(FORMERR, question), said + ": FORMERR (bytes after the message)"
    edns = 0 if edns_size is not None else None
    if edns is not None and edns_version != 0:
        return reply(BADVERS, None, edns=0), said + ": BADVERS (EDNS %d)" % edns_version
    if limit is not None:
        limit = min(edns_size, EDNS_SIZE) if edns_size else 512

    if qclass != CLASS_IN:
        return reply(REFUSED, question, edns=edns), said + ": REFUSED (class %d)" % qclass
    if not (qname == DOMAIN or qname.endswith("." + DOMAIN)):
        return reply(REFUSED, question, edns=edns), said + ": REFUSED (outside %s)" % DOMAIN
    if qtype in (251, 252):
        return reply(REFUSED, question, edns=edns), said + ": REFUSED (zone transfer)"

    soa = [(labels_of(DOMAIN), T_SOA, NEGATIVE_TTL,
            next(d for t, d in zone[DOMAIN] if t == T_SOA))]
    answers, owner, name, found = [], qlabels, qname, []
    for _ in range(8):  # follow CNAMEs, a few at most
        records = zone.get(name)
        if records is None:
            msg = reply(NXDOMAIN, question, answers, soa, edns)
            return msg, said + ": NXDOMAIN"
        cname = [d for t, d in records if t == T_CNAME]
        if cname and qtype != T_CNAME:
            answers.append((owner, T_CNAME, TTL, cname[0]))
            owner, name = cname[0], b".".join(cname[0]).decode("ascii")
            continue
        found = [(owner, t, TTL, d) for t, d in records
                 if t == qtype or (qtype == T_ANY and t in (T_A, T_AAAA))]
        answers += found
        break
    if not found:
        return reply(NOERROR, question, answers, soa, edns), said + ": no records"
    msg = reply(NOERROR, question, answers, (), edns)
    if limit is not None and len(msg) > limit:
        # Too big for UDP: the question alone, marked truncated, so the client asks again over
        # TCP (RFC 7766).
        return reply(NOERROR, question, (), (), edns, tc=True), said + ": truncated"
    return msg, said + ": %d answers" % len(answers)


# ------------------------------------------------------------------------------------------
# DHCP (RFC 2131, 2132).

DHCP_MAGIC = b"\x63\x82\x53\x63"
DHCPDISCOVER, DHCPOFFER, DHCPREQUEST, DHCPDECLINE, DHCPACK, DHCPNAK, DHCPRELEASE, DHCPINFORM = \
    range(1, 9)
DHCP_NAMES = {1: "DISCOVER", 2: "OFFER", 3: "REQUEST", 4: "DECLINE", 5: "ACK", 6: "NAK",
              7: "RELEASE", 8: "INFORM"}


def dhcp_options(data):
    """The options of a DHCP message as {code: bytes}; an option given more than once is
    joined (RFC 3396). None if they run past the end or never end."""
    opts, at = {}, 0
    while at < len(data):
        code = data[at]
        if code == 0:
            at += 1
            continue
        if code == 255:
            return opts
        if at + 2 > len(data) or at + 2 + data[at + 1] > len(data):
            return None
        opts[code] = opts.get(code, b"") + bytes(data[at + 2:at + 2 + data[at + 1]])
        at += 2 + data[at + 1]
    return None


class Lease:
    def __init__(self, addr, mac, expires, bound):
        self.addr, self.mac, self.expires, self.bound = addr, mac, expires, bound


# ------------------------------------------------------------------------------------------
# TCP (RFC 9293): enough of it to serve, politely, over a network that may lose segments.

FIN, SYN, RST, PSH, ACK = 0x01, 0x02, 0x04, 0x08, 0x10
SEQ = 0xFFFFFFFF
WINDOW = 65535
MAX_IN_FLIGHT = 128 * 1024
FIRST_RTO = 1.0  # seconds (RFC 6298)
MAX_RETRIES = 10
TIME_WAIT = 4.0  # seconds; a real host waits minutes, a test network needn't


def seq_lt(a, b):
    return a != b and ((a - b) & SEQ) > 0x7FFFFFFF


def seq_le(a, b):
    return a == b or seq_lt(a, b)


class Connection:
    """One TCP connection a client opened to one of the router's ports."""

    def __init__(self, router, family, local, lport, remote, rport, irs, opts, app):
        self.router = router
        self.family, self.local, self.lport = family, local, lport
        self.remote, self.rport = remote, rport
        self.state = "SYN-RECEIVED"
        self.iss = router.rng.getrandbits(32)
        self.snd_una, self.snd_nxt = self.iss, (self.iss + 1) & SEQ
        self.irs = irs
        self.rcv_nxt = (irs + 1) & SEQ
        # The peer's options from its SYN: the largest segment it takes, and window scaling
        # (RFC 7323), which is used only if both sides send it.
        default_mss = 536 if family == 4 else 1220
        self.mss = min(struct.unpack("!H", opts[2])[0] if 2 in opts and len(opts[2]) == 2
                       else default_mss, MTU - (40 if family == 4 else 60))
        self.scale = min(opts[3][0], 14) if 3 in opts and len(opts[3]) == 1 else None
        self.snd_wnd = 0
        self.out = bytearray()   # bytes sent or to send that aren't yet acknowledged
        self.out_at = 0          # where in `out` they start
        self.closing = False     # the app has nothing more to send: a FIN follows the data
        self.fin_at = None       # the FIN's sequence number, once sent
        self.fin_acked = False
        self.rto, self.timer, self.retries = FIRST_RTO, None, 0
        self.dupacks = 0
        self.ends = None
        self.app_kind = app
        self.app = None
        self.name = "%s %s:%d to port %d" % ("TCP", text_ip(remote), rport, lport)

    # What the app calls.
    def send(self, data):
        self.out += data
        self.output()

    def close(self):
        self.closing = True
        self.output()

    # Segments.
    def emit(self, seq, flags, data=b"", opts=b""):
        hdr = struct.pack("!HHIIHHHH", self.lport, self.rport, seq,
                          self.rcv_nxt if flags & ACK else 0,
                          ((20 + len(opts)) // 4) << 12 | flags, WINDOW, 0, 0) + opts
        self.router.send_ip(self.family, self.local, self.remote, PROTO_TCP,
                            hdr + bytes(data), checksummed=16)

    def syn_ack(self):
        # The largest segment we take: what fits in one frame after the IP and TCP headers.
        opts = struct.pack("!BBH", 2, 4, MTU - (40 if self.family == 4 else 60))
        if self.scale is not None:
            opts += b"\x01\x03\x03\x00"  # a no-op to align, then window scale 0
        self.emit(self.iss, SYN | ACK, opts=opts)
        self.arm()

    def arm(self):
        if self.timer is None:
            self.timer = self.router.now + self.rto

    def unacked(self):
        return len(self.out) - self.out_at

    def fin_seq(self):
        return (self.snd_una + self.unacked()) & SEQ

    def output(self):
        if self.state not in ("ESTABLISHED", "CLOSE-WAIT", "FIN-WAIT-1", "CLOSING",
                              "LAST-ACK"):
            return
        while True:
            in_flight = (self.snd_nxt - self.snd_una) & SEQ
            start = self.out_at + in_flight
            waiting = len(self.out) - start
            room = min(self.snd_wnd, MAX_IN_FLIGHT) - in_flight
            if waiting > 0 and room > 0:
                n = min(waiting, room, self.mss)
                self.emit(self.snd_nxt, ACK | (PSH if n == waiting else 0),
                          memoryview(self.out)[start:start + n])
                self.snd_nxt = (self.snd_nxt + n) & SEQ
                self.arm()
            elif waiting <= 0 and self.closing and not self.fin_acked and \
                    self.snd_nxt == self.fin_seq():
                self.fin_at = self.snd_nxt
                self.emit(self.snd_nxt, FIN | ACK)
                self.snd_nxt = (self.snd_nxt + 1) & SEQ
                if self.state == "ESTABLISHED":
                    self.state = "FIN-WAIT-1"
                elif self.state == "CLOSE-WAIT":
                    self.state = "LAST-ACK"
                self.arm()
            else:
                break
        if waiting > 0 and self.snd_wnd == 0:
            self.arm()  # a zero window: probe it when the timer runs out

    def segment(self, seq, ack, flags, win, data):
        r = self.router
        if self.state == "SYN-RECEIVED" and flags & SYN and not flags & ACK:
            if seq == self.irs:
                self.syn_ack()  # our SYN-ACK was lost; the client sent its SYN again
            return
        in_window = seq_le(self.rcv_nxt, seq) and seq_lt(seq, (self.rcv_nxt + WINDOW) & SEQ)
        if flags & RST:
            # RFC 5961: a reset is believed only at exactly the next sequence number; one
            # merely within the window gets a "challenge" ACK instead, which a real peer
            # answers with an exact reset and a forger can't.
            if seq == self.rcv_nxt:
                r.log("%s: reset by the client" % self.name)
                self.finish()
            elif in_window:
                self.emit(self.snd_nxt, ACK)
            return
        if flags & SYN:
            self.emit(self.snd_nxt, ACK)  # RFC 5961's challenge ACK for a SYN mid-connection
            return
        if not flags & ACK:
            return
        if self.state == "SYN-RECEIVED":
            if ack != self.snd_nxt:
                r.send_reset(self.family, self.local, self.remote, self.lport, self.rport,
                             ack, None)
                return
            self.state = "ESTABLISHED"
            self.snd_una = ack
            self.snd_wnd = win << (self.scale or 0)
            self.timer, self.retries, self.rto = None, 0, FIRST_RTO
            self.app = self.app_kind(self)
        elif seq_lt(self.snd_nxt, ack):
            self.emit(self.snd_nxt, ACK)  # acknowledges what was never sent
            return
        elif seq_lt(self.snd_una, ack):
            acked = (ack - self.snd_una) & SEQ
            self.out_at += min(acked, self.unacked())
            if self.out_at > 1 << 20:
                del self.out[:self.out_at]
                self.out_at = 0
            self.snd_una = ack
            self.timer, self.retries, self.rto, self.dupacks = None, 0, FIRST_RTO, 0
            if self.snd_una != self.snd_nxt:
                self.arm()
        elif ack == self.snd_una and not data and not flags & FIN and \
                self.snd_una != self.snd_nxt:
            self.dupacks += 1
            if self.dupacks == 3:  # fast retransmit (RFC 5681): resend the first lost segment
                n = min(self.unacked(), self.mss)
                if n:
                    self.emit(self.snd_una, ACK, memoryview(self.out)[self.out_at:self.out_at + n])
        self.snd_wnd = win << (self.scale or 0)

        if self.fin_at is not None and not self.fin_acked and \
                self.snd_una == (self.fin_at + 1) & SEQ:
            self.fin_acked = True
            if self.state == "FIN-WAIT-1":
                self.state = "FIN-WAIT-2"
            elif self.state == "CLOSING":
                self.time_wait()
            elif self.state == "LAST-ACK":
                self.finish()
                return

        if data or flags & FIN:
            if seq_lt(seq, self.rcv_nxt):  # starts with bytes we already have
                skip = (self.rcv_nxt - seq) & SEQ
                if skip > len(data):  # all of it, FIN too: just acknowledge it again
                    data, flags = b"", flags & ~FIN
                else:
                    data, seq = data[skip:], self.rcv_nxt
            if seq == self.rcv_nxt and self.state in ("ESTABLISHED", "FIN-WAIT-1",
                                                       "FIN-WAIT-2"):
                data = data[:WINDOW]
                self.rcv_nxt = (self.rcv_nxt + len(data)) & SEQ
                if flags & FIN:
                    self.rcv_nxt = (self.rcv_nxt + 1) & SEQ
                    if self.state == "ESTABLISHED":
                        self.state = "CLOSE-WAIT"
                    elif self.state == "FIN-WAIT-1":
                        self.state = "CLOSING"
                    else:
                        self.time_wait()
                self.emit(self.snd_nxt, ACK)
                if data and self.app:
                    self.app.data(bytes(data))
                if flags & FIN and self.app:
                    self.app.eof()
            else:
                self.emit(self.snd_nxt, ACK)  # out of order or a repeat: say what we expect
        self.output()

    def time_wait(self):
        self.state = "TIME-WAIT"
        self.timer = None
        self.ends = self.router.now + TIME_WAIT

    def finish(self):
        self.state = "CLOSED"
        self.router.conns.pop((self.family, self.remote, self.rport, self.local, self.lport),
                              None)

    def tick(self, now):
        if self.ends is not None and now >= self.ends:
            self.finish()
            return
        if self.timer is None or now < self.timer:
            return
        self.timer = None
        self.retries += 1
        if self.retries > MAX_RETRIES:
            self.router.log("%s: no answer after %d tries; giving up" % (self.name,
                                                                          MAX_RETRIES))
            self.emit(self.snd_nxt, RST | ACK)
            self.finish()
            return
        self.rto = min(self.rto * 2, 30.0)
        if self.state == "SYN-RECEIVED":
            self.syn_ack()
            return
        in_flight = (self.snd_nxt - self.snd_una) & SEQ
        if in_flight == 0 and self.snd_wnd == 0 and self.unacked() > 0:
            # A zero-window probe: one byte past the window, which the client acknowledges
            # with its current window (RFC 9293, 3.8.6.1).
            self.emit(self.snd_nxt, ACK, self.out[self.out_at:self.out_at + 1])
            self.snd_nxt = (self.snd_nxt + 1) & SEQ
            self.arm()
            return
        # Go back to the first unacknowledged byte and send from there again.
        self.snd_nxt = self.snd_una
        self.dupacks = 0
        self.output()
        self.arm()

    def deadline(self):
        times = [t for t in (self.timer, self.ends) if t is not None]
        return min(times) if times else None


class HttpApp:
    """HTTP/1.0 and 1.1 (RFC 9112), one request a connection, then closed."""

    def __init__(self, conn):
        self.conn, self.buf, self.done = conn, b"", False

    def respond(self, status, ctype=b"text/plain", body=b"", head=False, extra=b""):
        self.done = True
        hdr = (b"HTTP/1.1 " + status + b"\r\nServer: testnet\r\nContent-Type: " + ctype +
               b"\r\nContent-Length: " + str(len(body)).encode() +
               b"\r\nConnection: close\r\n" + extra + b"\r\n")
        self.conn.send(hdr if head else hdr + body)
        self.conn.close()

    def data(self, data):
        if self.done:
            return
        self.buf += data
        end = self.buf.find(b"\r\n\r\n")
        if end < 0:
            if len(self.buf) > 8192:
                self.respond(b"431 Request Header Fields Too Large")
            return
        parts = self.buf[:self.buf.find(b"\r\n")].split(b" ")
        log = self.conn.router.log
        if len(parts) != 3 or parts[2] not in (b"HTTP/1.0", b"HTTP/1.1"):
            log("%s: a request that couldn't be read" % self.conn.name)
            return self.respond(b"400 Bad Request", body=b"Bad request\n")
        method, path = parts[0], parts[1]
        if method not in (b"GET", b"HEAD"):
            return self.respond(b"405 Method Not Allowed", body=b"GET or HEAD only\n",
                                extra=b"Allow: GET, HEAD\r\n")
        if path in REDIRECTS:
            log("%s: %s %s: 302" % (self.conn.name, method.decode(), path.decode()))
            return self.respond(b"302 Found", body=b"Moved\n", head=method == b"HEAD",
                                extra=b"Location: " + REDIRECTS[path] + b"\r\n")
        page = PAGES.get(path)
        if page is None:
            log("%s: %s %s: 404" % (self.conn.name, method.decode(), path.decode("latin-1")))
            return self.respond(b"404 Not Found", body=b"Not found\n", head=method == b"HEAD")
        ctype, body = page
        if body is None:
            body = big_page(PAGE_SIZES[path])
        log("%s: %s %s: 200, %d bytes" % (self.conn.name, method.decode(), path.decode(),
                                          len(body)))
        self.respond(b"200 OK", ctype, body, head=method == b"HEAD")

    def eof(self):
        if not self.done:
            self.done = True
            self.conn.close()


class DnsTcpApp:
    """DNS over TCP (RFC 7766): each message after its length as two bytes."""

    def __init__(self, conn):
        self.conn, self.buf = conn, b""

    def data(self, data):
        self.buf += data
        while len(self.buf) >= 2:
            n = struct.unpack("!H", self.buf[:2])[0]
            if len(self.buf) < 2 + n:
                return
            query, self.buf = self.buf[2:2 + n], self.buf[2 + n:]
            msg, said = dns_answer(self.conn.router.zone, query, None)
            self.conn.router.log("DNS over TCP from %s: %s" % (text_ip(self.conn.remote), said))
            if msg is None:
                return self.conn.close()
            self.conn.send(struct.pack("!H", len(msg)) + msg)

    def eof(self):
        self.conn.close()


class EchoApp:
    """Echo (RFC 862): everything sent comes back."""

    def __init__(self, conn):
        self.conn = conn

    def data(self, data):
        self.conn.send(data)

    def eof(self):
        self.conn.close()


class TlsApp:
    """HTTPS: the web server behind TLS 1.3. Python's ssl module (OpenSSL) works on two memory
    buffers rather than a socket: what arrives on the connection goes into one, what it writes
    comes out of the other onto the connection, so TLS runs over this program's own TCP."""

    context = None  # set by enable_tls

    def __init__(self, conn):
        self.conn = conn
        self.router, self.name = conn.router, conn.name + " (TLS)"
        self.incoming, self.outgoing = ssl.MemoryBIO(), ssl.MemoryBIO()
        self.tls = TlsApp.context.wrap_bio(self.incoming, self.outgoing, server_side=True)
        self.inner = HttpApp(self)  # which sends and closes through this, as its connection
        self.handshaken = False

    # What HttpApp calls, as if this were its connection.
    def send(self, data):
        self.tls.write(data)
        self.flush()

    def close(self):
        try:
            self.tls.unwrap()  # close_notify
        except ssl.SSLError:
            pass  # the client's own close_notify hasn't come; ours is sent all the same
        self.flush()
        self.conn.close()

    def flush(self):
        out = self.outgoing.read()
        if out:
            self.conn.send(out)

    # What the connection calls.
    def data(self, data):
        self.incoming.write(data)
        try:
            if not self.handshaken:
                self.tls.do_handshake()
                self.handshaken = True
                self.router.log("%s: %s, %s" % (self.name, self.tls.version(), self.tls.cipher()[0]))
            while True:
                plain = self.tls.read(65536)
                if not plain:
                    break
                self.inner.data(plain)
        except ssl.SSLWantReadError:
            pass
        except ssl.SSLError as e:
            self.router.log("%s: TLS failed: %s" % (self.name, e))
            self.flush()
            self.conn.close()
            return
        self.flush()

    def eof(self):
        self.inner.eof()


class Aes128:
    """AES-128 encryption (FIPS 197), for NTS: Python has none of its own. It is slow, and
    nothing here is secret."""

    def __init__(self, key):
        if not Aes128.SBOX:
            Aes128.SBOX = Aes128.make_sbox()
        words = [list(key[i:i + 4]) for i in range(0, 16, 4)]
        rcon = 1
        for i in range(4, 44):
            t = list(words[i - 1])
            if i % 4 == 0:
                t = [self.SBOX[b] for b in t[1:] + t[:1]]
                t[0] ^= rcon
                rcon = self.double(rcon)
            words.append([a ^ b for a, b in zip(words[i - 4], t)])
        self.keys = [sum(words[r * 4:r * 4 + 4], []) for r in range(11)]

    SBOX = []

    @staticmethod
    def double(x):
        return (x << 1) ^ (0x11b if x & 0x80 else 0)

    @staticmethod
    def make_sbox():
        # The inverse in GF(2^8), found through powers of 3, then the affine map (5.1.1).
        exp, x = [], 1
        for _ in range(255):
            exp.append(x)
            x ^= Aes128.double(x)
        log = {v: i for i, v in enumerate(exp)}
        sbox = []
        for b in range(256):
            inv = exp[-log[b] % 255] if b else 0
            s = 0x63
            for n in range(5):
                s ^= (inv << n | inv >> (8 - n)) & 0xFF
            sbox.append(s)
        return sbox

    def encrypt(self, block):
        s = [a ^ b for a, b in zip(block, self.keys[0])]
        for r in range(1, 11):
            s = [self.SBOX[s[(i + 4 * (i % 4)) % 16]] for i in range(16)]  # and ShiftRows
            if r < 10:
                mixed = []
                for c in range(0, 16, 4):
                    a = s[c:c + 4]
                    every = a[0] ^ a[1] ^ a[2] ^ a[3]
                    mixed += [a[i] ^ every ^ self.double(a[i] ^ a[(i + 1) % 4]) for i in range(4)]
                s = mixed
            s = [a ^ b for a, b in zip(s, self.keys[r])]
        return bytes(s)


class AesSiv:
    """AES-SIV-CMAC-256 (RFC 5297), which NTS uses."""

    def __init__(self, key):
        self.mac_aes, self.ctr_aes = Aes128(key[:16]), Aes128(key[16:])

    @staticmethod
    def dbl(b):
        n = int.from_bytes(b, "big") << 1
        return ((n ^ (0x87 if n >> 128 else 0)) & ((1 << 128) - 1)).to_bytes(16, "big")

    def cmac(self, m):
        k1 = self.dbl(self.mac_aes.encrypt(bytes(16)))
        blocks = [m[i:i + 16] for i in range(0, len(m), 16)] or [b""]
        if len(blocks[-1]) == 16:
            blocks[-1] = xor(blocks[-1], k1)
        else:
            blocks[-1] = xor((blocks[-1] + b"\x80").ljust(16, b"\0"), self.dbl(k1))
        x = bytes(16)
        for b in blocks:
            x = self.mac_aes.encrypt(xor(x, b))
        return x

    def s2v(self, ad, plain):
        d = self.cmac(bytes(16))
        for a in ad:
            d = xor(self.dbl(d), self.cmac(a))
        if len(plain) >= 16:
            return self.cmac(plain[:-16] + xor(plain[-16:], d))
        return self.cmac(xor(self.dbl(d), (plain + b"\x80").ljust(16, b"\0")))

    def ctr(self, iv, data):
        q = int.from_bytes(iv, "big") & ~(1 << 63 | 1 << 31)
        out = b""
        for i in range(0, len(data), 16):
            key = self.ctr_aes.encrypt(((q + i // 16) % (1 << 128)).to_bytes(16, "big"))
            out += xor(data[i:i + 16], key)
        return out

    def seal(self, ad, plain):
        iv = self.s2v(ad, plain)
        return iv + self.ctr(iv, plain)

    def open(self, ad, sealed):
        """The plaintext, or None if it wasn't sealed with this key and `ad`."""
        plain = self.ctr(sealed[:16], sealed[16:])
        return plain if self.s2v(ad, plain) == sealed[:16] else None


def xor(a, b):
    """The bytes of the shorter one, each XORed with the other's."""
    return bytes(x ^ y for x, y in zip(a, b))


def expand_label(digest, secret, label, context, length):
    """TLS 1.3's HKDF-Expand-Label (RFC 8446, 7.1), for at most one hash's worth."""
    label = b"tls13 " + label
    info = struct.pack("!HB", length, len(label)) + label + bytes([len(context)]) + context
    return hmac.new(secret, info + b"\x01", digest).digest()[:length]


# Where the time server given to those who ask for `test.pbr`'s keys answers: a port of its own,
# as some real ones have.
NTS_PORT = 4123
NTS_COOKIES = 8


class NtsApp(TlsApp):
    """NTS key establishment (RFC 8915, section 4), on port 4460: over TLS, the client says what
    it can do, and gets cookies. The keys come from the TLS connection. Python's ssl module
    can't draw them ("export keying material"), but it writes a log of a connection's secrets
    (`keylog_filename`, meant for Wireshark), and the one everything is exported from is there.

    A real server's cookies hold the keys themselves, encrypted. These are random numbers, and
    `cookies` remembers whose they are: each is good once, so a client that used one twice (which
    would let a watcher follow it) is found out."""

    context = None  # set by enable_tls
    keylog = None
    cookies = {}

    def __init__(self, conn):
        super().__init__(conn)
        self.tls = NtsApp.context.wrap_bio(self.incoming, self.outgoing, server_side=True)
        self.inner = NtsRecords(self)
        self.hello = b""

    def data(self, data):
        if len(self.hello) < 43:
            self.hello += data
        super().data(data)

    def exported(self, server_to_client):
        random = self.hello[11:43].hex()  # after the record's, message's and version's bytes
        NtsApp.keylog.seek(0)
        secret = next(bytes.fromhex(line.split()[2]) for line in NtsApp.keylog.read().decode().splitlines()
                      if line.startswith("EXPORTER_SECRET " + random))
        digest = {32: hashlib.sha256, 48: hashlib.sha384}[len(secret)]
        label = b"EXPORTER-network-time-security"
        mine = expand_label(digest, secret, label, digest(b"").digest(), len(secret))
        context = digest(struct.pack("!HHB", 0, 15, server_to_client)).digest()
        return expand_label(digest, mine, b"exporter", context, 32)

    @staticmethod
    def new_cookie(keys):
        cookie = os.urandom(100)
        NtsApp.cookies[cookie] = keys
        return cookie

    @staticmethod
    def note_name(tls, name, _context):
        """Called with the name the client asked for (SNI)."""
        tls.name_asked = name


class NtsRecords:
    """What is said inside an NtsApp's TLS."""

    def __init__(self, app):
        self.app, self.asked = app, b""

    def eof(self):
        self.app.conn.close()

    def data(self, data):
        app = self.app
        self.asked += data
        want = b"\x80\x01\0\x02\0\0" b"\x80\x04\0\x02\0\x0f" b"\x80\0\0\0"
        if len(self.asked) < len(want):
            return
        if self.asked != want or app.tls.selected_alpn_protocol() != "ntske/1":
            app.router.log("%s: NTS: not the question expected: %s" % (app.name, self.asked.hex()))
            app.send(struct.pack("!HHH", 0x8002, 2, 1) + b"\x80\0\0\0")
            return app.close()
        keys = AesSiv(app.exported(0)), AesSiv(app.exported(1))
        out = want[:12]
        for _ in range(NTS_COOKIES):
            cookie = app.new_cookie(keys)
            out += struct.pack("!HH", 5, len(cookie)) + cookie
        name = getattr(app.tls, "name_asked", None)
        if name == DOMAIN:
            server = b"router." + DOMAIN.encode()
            out += struct.pack("!HH", 6, len(server)) + server
            out += struct.pack("!HHH", 7, 2, NTS_PORT)
        app.send(out + b"\x80\0\0\0")
        app.router.log("%s: NTS keys agreed for %s" % (app.name, name))
        app.close()


def nts_answer(header, m, log):
    """The answer to NTP question `m`, which has NTS's extension fields (RFC 8915, 5.7): `header`
    is its 48 bytes. None: the question can't be believed."""
    fields, at = [], 48
    while at + 4 <= len(m):
        kind, length = struct.unpack_from("!HH", m, at)
        if length < 4 or length % 4 or at + length > len(m):
            return log("NTS: an extension field of %d bytes" % length)
        fields.append((kind, at, m[at + 4:at + length]))
        at += length
    if [f[0] for f in fields[:2]] != [0x0104, 0x0204] or fields[-1][0] != 0x0404:
        return log("NTS: not the fields expected: %s" % [hex(f[0]) for f in fields])
    unique, cookie, (_, sealed_at, seal) = fields[0][2], fields[1][2], fields[-1]
    echo = struct.pack("!HH", 0x0104, 4 + len(unique)) + unique
    keys = NtsApp.cookies.pop(cookie, None)
    if keys is None or NtsApp.refuse:
        log("NTS: a cookie unknown, or used before: refused")
        return header[:1] + b"\0" + header[2:12] + b"NTSN" + header[16:] + echo
    nonce_len, sealed_len = struct.unpack_from("!HH", seal)
    nonce, sealed = seal[4:4 + nonce_len], seal[4 + nonce_len:4 + nonce_len + sealed_len]
    if len(unique) < 32 or keys[0].open([m[:sealed_at], nonce], sealed) != b"":
        return log("NTS: a question that wasn't made with the keys agreed")
    # A new cookie for the one spent, and one for each placeholder.
    fresh = b""
    for _ in range(1 + sum(f[0] == 0x0304 and len(f[2]) == len(cookie) for f in fields)):
        new = NtsApp.new_cookie(keys)
        fresh += struct.pack("!HH", 0x0204, 4 + len(new)) + new
    nonce = os.urandom(16)
    sealed = keys[1].seal([header + echo, nonce], fresh)
    body = struct.pack("!HH", 16, len(sealed)) + nonce + sealed
    log("NTS: a proved answer, with %d cookies" % (len(fresh) // 104))
    return header + echo + struct.pack("!HH", 0x0404, 4 + len(body)) + body


NtsApp.refuse = False  # for tests: every cookie is refused, as after a server loses its key


def enable_tls(cert, key, log):
    """Serves HTTPS on port 443 and NTS's keys on 4460 with `cert` and `key`, if both exist."""
    if not (os.path.exists(cert) and os.path.exists(key)):
        log("no TLS certificate at %s: ports 443 and 4460 stay closed" % cert)
        return
    nts = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    nts.minimum_version = ssl.TLSVersion.TLSv1_3
    nts.load_cert_chain(cert, key)
    nts.set_alpn_protocols(["ntske/1"])
    nts.sni_callback = NtsApp.note_name
    # The log is a file already deleted, reached through its open handle: nothing is left behind
    # however this program ends.
    NtsApp.keylog = tempfile.TemporaryFile()
    nts.keylog_filename = "/proc/self/fd/%d" % NtsApp.keylog.fileno()
    NtsApp.context = nts
    LISTENERS[4460] = NtsApp
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(cert, key)
    TlsApp.context = ctx
    LISTENERS[443] = TlsApp


LISTENERS = {80: HttpApp, 53: DnsTcpApp, 7: EchoApp}


# ------------------------------------------------------------------------------------------
# Hostile mode (see the top).

HOSTILE_PORT = 7777
LIE4 = bytes([6, 6, 6, 6])
LIE6 = socket.inet_pton(socket.AF_INET6, "2001:db8:bad::6")
BAD_PREFIX = socket.inet_pton(socket.AF_INET6, "2001:db8:bad::")
FAKE_LL = socket.inet_pton(socket.AF_INET6, "fe80::bad")
FAKE_ULA = socket.inet_pton(socket.AF_INET6, "fd77::bad")


class Hostile:
    """The attacks, against one machine at a time."""

    def __init__(self, router):
        self.r = router
        self.dns_armed = False

    def request(self, family, src, dst, sport, text):
        parts = text.split()
        if len(parts) < 3 or parts[0] != "attack" or not parts[2].isdigit():
            return self.r.send_udp(family, dst, src, HOSTILE_PORT, sport, b"what?")
        name, port, args = parts[1], int(parts[2]), parts[3:]
        attack = getattr(self, "attack_" + name, None)
        if attack is None:
            return self.r.send_udp(family, dst, src, HOSTILE_PORT, sport,
                                   b"unknown " + name.encode())
        self.r.log("hostile: %s against %s" % (name, text_ip(src)))
        attack(family, src, dst, port, args)
        self.r.send_udp(family, dst, src, HOSTILE_PORT, sport, b"done " + name.encode())

    # Building packets that are wrong on purpose.
    def ip_packet(self, family, src, dst, proto, payload, ident=None, frag=0, hop=64):
        """An IP header (IPv4's with a correct checksum) and `payload`, as bytes."""
        if family == 4:
            ident = self.r.ident if ident is None else ident
            hdr = bytearray(struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), ident,
                                        frag, hop, proto, 0, src, dst))
            struct.pack_into("!H", hdr, 10, checksum(hdr))
            return bytes(hdr) + payload
        return struct.pack("!IHBB", 6 << 28, len(payload), proto, hop) + src + dst + payload

    def raw(self, family, dst, packet, mac=None):
        mac = mac or self.r.mac_for(dst)
        if mac is not None:
            self.r.ether(mac, ETH_IPV4 if family == 4 else ETH_IPV6, packet)

    def udp_segment(self, src, dst, sport, dport, data, wrong=False):
        seg = bytearray(struct.pack("!HHHH", sport, dport, 8 + len(data), 0) + data)
        c = checksum(pseudo_header(src, dst, PROTO_UDP, len(seg)) + seg) or 0xFFFF
        if wrong:
            c = (c ^ 0x5A5A) or 0x1234  # wrong, and never 0 (no checksum, for IPv4)
        struct.pack_into("!H", seg, 6, c)
        return bytes(seg)

    # The attacks.
    def attack_hello(self, family, guest, me, port, args):
        pass

    def attack_checksums(self, family, guest, me, port, args):
        self.raw(family, guest, self.ip_packet(family, me, guest, PROTO_UDP, self.udp_segment(
            me, guest, 9999, port, b"a bad UDP checksum", wrong=True)))
        if family == 4:
            pkt = bytearray(self.ip_packet(4, me, guest, PROTO_UDP, self.udp_segment(
                me, guest, 9999, port, b"a bad IPv4 header checksum")))
            pkt[10] ^= 0x5A
            self.raw(4, guest, bytes(pkt))
        # A ping with a bad checksum, which must not be answered (nor crash anything), and a
        # TCP SYN with one.
        echo = bytearray(struct.pack("!BBHHH", 8 if family == 4 else 128, 0, 0, 1, 1) + b"x" * 8)
        if family == 4:
            struct.pack_into("!H", echo, 2, checksum(echo) ^ 0x5A5A)
            proto = PROTO_ICMP
        else:
            c = checksum(pseudo_header(me, guest, PROTO_ICMP6, len(echo)) + echo)
            struct.pack_into("!H", echo, 2, c ^ 0x5A5A)
            proto = PROTO_ICMP6
        self.raw(family, guest, self.ip_packet(family, me, guest, proto, bytes(echo)))
        syn = bytearray(struct.pack("!HHIIHHHH", 9999, port, 1, 0, 5 << 12 | SYN, WINDOW, 0, 0))
        c = checksum(pseudo_header(me, guest, PROTO_TCP, len(syn)) + syn)
        struct.pack_into("!H", syn, 16, c ^ 0x5A5A)
        self.raw(family, guest, self.ip_packet(family, me, guest, PROTO_TCP, bytes(syn)))

    def fragments(self, family, me, guest, seg, pieces, ident):
        """Sends UDP segment `seg` as fragments: `pieces` is a list of (start, end) byte
        ranges of it, each start a multiple of 8, sent in the order given."""
        for start, end in pieces:
            more = end < len(seg)
            body = seg[start:end]
            if family == 4:
                frag = (start // 8) | (0x2000 if more else 0)
                self.raw(4, guest, self.ip_packet(4, me, guest, PROTO_UDP, body, ident, frag))
            else:
                # The fragment header (RFC 8200, 4.5): next header, reserved, offset in units of
                # 8 bytes with the "more" flag, and the identification.
                fh = struct.pack("!BBHI", PROTO_UDP, 0, (start // 8) << 3 | (1 if more else 0),
                                 ident)
                self.raw(6, guest, self.ip_packet(6, me, guest, 44, fh + body))

    def attack_fragments(self, family, guest, me, port, args):
        ident = self.r.rng.getrandbits(16 if family == 4 else 32)
        whole = b"whole, from three fragments out of order: " + bytes(range(256)) * 8
        seg = self.udp_segment(me, guest, 9999, port, whole)
        n = len(seg)
        self.fragments(family, me, guest, seg, [(1200, n), (0, 600), (600, 1200)], ident)
        # Overlapping: the second piece starts 8 bytes inside the first (RFC 5722: abandon).
        seg = self.udp_segment(me, guest, 9999, port, b"overlapping fragments: " + b"o" * 1500)
        self.fragments(family, me, guest, seg, [(0, 800), (792, len(seg))], ident + 1)
        # A piece that would end past 65535 bytes, the most an IP packet can hold.
        body = b"z" * 64
        if family == 4:
            self.raw(4, guest, self.ip_packet(4, me, guest, PROTO_UDP, body, ident + 2,
                                              (65520 // 8) | 0x2000))
        else:
            fh = struct.pack("!BBHI", PROTO_UDP, 0, (65520 // 8) << 3 | 1, ident + 2)
            self.raw(6, guest, self.ip_packet(6, me, guest, 44, fh + body))

    def attack_flood(self, family, guest, me, port, args):
        rng = self.r.rng
        for i in range(3000):
            echo = bytearray(struct.pack("!BBHHH", 8 if family == 4 else 128, 0, 0, 0x77, i))
            if family == 4:
                struct.pack_into("!H", echo, 2, checksum(echo))
                self.raw(4, guest, self.ip_packet(4, me, guest, PROTO_ICMP, bytes(echo)))
            else:
                c = checksum(pseudo_header(me, guest, PROTO_ICMP6, len(echo)) + echo)
                struct.pack_into("!H", echo, 2, c)
                self.raw(6, guest, self.ip_packet(6, me, guest, PROTO_ICMP6, bytes(echo)))
        for i in range(3000):
            self.raw(family, guest, self.ip_packet(family, me, guest, PROTO_UDP,
                                                   self.udp_segment(me, guest, 9999, 9,
                                                                    b"flood")))
        # Made-up machines asking for the guest, each from its own hardware address: the guest
        # learns each as a neighbour, which fills its cache.
        mac = self.r.mac_for(guest)
        for i in range(2000):
            fake_mac = bytes([2, 0x66]) + struct.pack("!I", rng.getrandbits(32))
            if family == 4:
                fake_ip = NET4[:3] + bytes([200 + i % 50])
                arp = struct.pack("!HHBBH", 1, ETH_IPV4, 6, 4, 1) + fake_mac + fake_ip + \
                    b"\0" * 6 + guest
                self.r.send_frame(BROADCAST_MAC + fake_mac + struct.pack("!H", ETH_ARP) + arp)
            elif mac is not None:
                fake_ip = b"\xfe\x80" + b"\0" * 6 + fake_mac[:3] + b"\xff\xfe" + fake_mac[3:]
                ns = bytearray(struct.pack("!BBHI", 135, 0, 0, 0) + guest +
                               struct.pack("!BB", 1, 1) + fake_mac)
                c = checksum(pseudo_header(fake_ip, guest, PROTO_ICMP6, len(ns)) + ns)
                struct.pack_into("!H", ns, 2, c)
                pkt = self.ip_packet(6, fake_ip, guest, PROTO_ICMP6, bytes(ns), hop=255)
                self.r.send_frame(mac + fake_mac + struct.pack("!H", ETH_IPV6) + pkt)

    def attack_reset(self, family, guest, me, port, args):
        theirs = int(args[0]) if args and args[0].isdigit() else -1
        conn = next((c for c in self.r.conns.values() if c.lport == 7 and c.rport == theirs),
                    None)
        if conn is None:
            self.r.log("hostile: no echo connection from port %d" % theirs)
            return

        def segment(seq, ack, flags, data=b""):
            hdr = struct.pack("!HHIIHHHH", conn.lport, conn.rport, seq & SEQ, ack & SEQ,
                              5 << 12 | flags, WINDOW, 0, 0)
            self.r.send_ip(conn.family, conn.local, conn.remote, PROTO_TCP, hdr + data,
                           checksummed=16)

        nxt, ack = conn.snd_nxt, conn.rcv_nxt
        segment(nxt + (1 << 30), ack, RST | ACK)           # far outside the window
        segment(nxt + 1, ack, RST | ACK)                   # inside it, but not exactly next
        segment(nxt, ack, SYN)                             # a SYN mid-connection
        segment(nxt + (1 << 30), ack, ACK | PSH, b"forged data")
        segment(nxt, ack + (1 << 20), ACK | PSH, b"")      # acknowledging bytes never sent

    def attack_ra(self, family, guest, me, port, args):
        if not self.r.ipv6:
            return

        def advert(src, prefix_no, hop=255, plen=64, valid=86400, preferred=14400,
                   bad_sum=False):
            prefix = BAD_PREFIX[:6] + struct.pack("!H", prefix_no) + b"\0" * 8
            msg = bytearray(struct.pack("!BBHBBHII", 134, 0, 0, 64, 0, 1800, 0, 0))
            msg += struct.pack("!BB", 1, 1) + bytes([2, 0x66, 0, 0, 0, prefix_no])
            msg += struct.pack("!BBBBIII", 3, 4, plen, 0xC0, valid, preferred, 0) + prefix
            c = checksum(pseudo_header(src, ALL_NODES, PROTO_ICMP6, len(msg)) + msg)
            struct.pack_into("!H", msg, 2, c ^ (0x5A5A if bad_sum else 0))
            self.raw(6, ALL_NODES, self.ip_packet(6, src, ALL_NODES, PROTO_ICMP6, bytes(msg),
                                                  hop=hop))

        advert(FAKE_LL, 1, hop=64)                       # come through a router
        advert(FAKE_ULA, 2)                              # not from a link-local address
        advert(FAKE_LL, 3, bad_sum=True)                 # a bad checksum
        advert(FAKE_LL, 4, valid=600, preferred=86400)   # preferred longer than valid
        advert(FAKE_LL, 5, plen=96)                      # not a 64-bit prefix (RFC 4862)

    def attack_dns(self, family, guest, me, port, args):
        self.dns_armed = True

    def dns_question(self, family, src, dst, sport, query, answer):
        """A question about slow.test.pbr while armed: the forgeries now, the truth later."""
        if len(query) < 12:
            return
        ident = struct.unpack("!H", query[:2])[0]
        lie = LIE4 if query.find(b"\x00\x01\x00\x01", 12) > 0 else LIE6
        rtype = T_A if lie == LIE4 else T_AAAA

        def forged(ident, name, rtype):
            w = DnsWriter()
            labels = labels_of(name)
            head = struct.pack("!HHHHHH", ident, 0x8180, 1, 1, 0, 0)
            w.buf += head
            w.name(labels)
            w.buf += struct.pack("!HH", rtype, CLASS_IN)
            w.record(labels, rtype, TTL, lie)
            return bytes(w.buf)

        name = "slow." + DOMAIN
        other4 = NET4[:3] + b"\x02"
        other6 = FAKE_ULA
        self.r.send_udp(family, dst, src, 53, sport, forged(ident ^ 0x5A5A, name, rtype))
        self.r.send_udp(family, dst, src, 5353, sport, forged(ident, name, rtype))
        self.r.send_udp(family, dst, src, 53, sport, forged(ident, "slox." + DOMAIN, rtype))
        self.r.send_udp(family, other4 if family == 4 else other6, src, 53, sport,
                        forged(ident, name, rtype))
        if answer is not None:
            self.r.later(0.3, lambda: self.r.send_udp(family, dst, src, 53, sport, answer))
MAX_CONNECTIONS = 256


# ------------------------------------------------------------------------------------------
# The router: given frames and the time, it sends frames. It does no I/O of its own, so the
# tests can drive it directly.

class Router:
    def __init__(self, send, ipv4=True, ipv6=True, lease=3600, ntp_offset=0.0,
                 ra_interval=60.0, log=None, wall=time.time, seed=None, ntp_servers=3,
                 hostile=False):
        self.send_frame = send
        self.ipv4, self.ipv6 = ipv4, ipv6
        self.lease_time = lease
        self.ntp_offset = ntp_offset
        # The IPv4 addresses answering NTP: the router's, and up to two more.
        self.ntp4 = [ROUTER4, NET4[:3] + b"\x02", NET4[:3] + b"\x03"][:max(1, min(3, ntp_servers))]
        self.ra_interval = ra_interval
        self.hostile = Hostile(self) if hostile else None
        self.pending = []  # (when, what to do): replies held back on purpose
        self.log = log or (lambda line: None)
        self.wall = wall
        self.rng = random.Random(seed)
        self.zone = make_zone(ipv4, ipv6)
        self.now = 0.0
        self.neighbours = {}  # IP address -> Ethernet address, learned from what arrives
        self.leases = {}      # client key -> Lease
        self.declined = {}    # address -> until when it isn't offered
        self.conns = {}
        self.next_ra = 0.0
        self.ident = 0
        self.drops = {}
        self.mine6 = {ROUTER6, ROUTER_LL, ALL_NODES, ALL_ROUTERS, solicited_node(ROUTER6),
                      solicited_node(ROUTER_LL)}

    def drop(self, reason):
        """Counts something thrown away, and says so the first time each kind is seen."""
        self.drops[reason] = self.drops.get(reason, 0) + 1
        if self.drops[reason] == 1:
            self.log("dropped: %s (said once; counted after)" % reason)

    # Time.
    def later(self, seconds, what):
        """Does `what` in `seconds`."""
        self.pending.append((self.now + seconds, what))

    def poll(self, now):
        """Does whatever is due by `now`; answers when it next needs calling (or None)."""
        self.now = now
        due = [w for w in self.pending if w[0] <= now]
        self.pending = [w for w in self.pending if w[0] > now]
        for _, what in due:
            what()
        if self.ipv6 and now >= self.next_ra:
            self.send_ra(ALL_NODES, None)
            self.next_ra = now + self.ra_interval
        for conn in list(self.conns.values()):
            conn.tick(now)
        times = [c.deadline() for c in self.conns.values()]
        times = [t for t in times if t is not None] + [w[0] for w in self.pending]
        if self.ipv6:
            times.append(self.next_ra)
        return min(times) if times else None

    # Sending.
    def ether(self, dst_mac, etype, payload):
        self.send_frame(dst_mac + ROUTER_MAC + struct.pack("!H", etype) + bytes(payload))

    def mac_for(self, ip):
        if len(ip) == 4 and ip in (BROADCAST4, SUBNET_BROADCAST4):
            return BROADCAST_MAC
        if len(ip) == 16 and ip[0] == 0xFF:
            return multicast_mac6(ip)
        return self.neighbours.get(ip)

    def send_ip(self, family, src, dst, proto, payload, mac=None, hop=64, checksummed=None):
        """Sends a packet; `checksummed` is the offset of a UDP, TCP or ICMPv6 checksum to
        fill in from the pseudo-header."""
        mac = mac or self.mac_for(dst)
        if mac is None:
            return self.drop("no Ethernet address known for %s" % text_ip(dst))
        payload = bytearray(payload)
        if checksummed is not None:
            struct.pack_into("!H", payload, checksummed, 0)
            c = checksum(pseudo_header(src, dst, proto, len(payload)) + payload)
            if proto == PROTO_UDP and c == 0:
                c = 0xFFFF  # RFC 768: a computed zero is sent as all ones
            struct.pack_into("!H", payload, checksummed, c)
        if family == 4:
            self.ident = (self.ident + 1) & 0xFFFF
            hdr = bytearray(struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload),
                                        self.ident, 0x4000, hop, proto, 0, src, dst))
            struct.pack_into("!H", hdr, 10, checksum(hdr))
            self.ether(mac, ETH_IPV4, hdr + payload)
        else:
            hdr = struct.pack("!IHBB", 6 << 28, len(payload), proto, hop) + src + dst
            self.ether(mac, ETH_IPV6, hdr + payload)

    def send_udp(self, family, src, dst, sport, dport, data, mac=None):
        seg = struct.pack("!HHHH", sport, dport, 8 + len(data), 0) + data
        self.send_ip(family, src, dst, PROTO_UDP, seg, mac=mac, checksummed=6)

    def send_reset(self, family, local, remote, lport, rport, seq, ack):
        """A reset answering a segment no connection wants (RFC 9293, 3.10.7.1)."""
        flags = RST if ack is None else RST | ACK
        seg = struct.pack("!HHIIHHHH", lport, rport, seq & SEQ, (ack or 0) & SEQ,
                          5 << 12 | flags, 0, 0, 0)
        self.send_ip(family, local, remote, PROTO_TCP, seg, checksummed=16)

    # Receiving.
    def receive(self, frame, now):
        self.now = now
        if len(frame) < 14:
            return self.drop("a frame shorter than its header")
        if len(frame) > MAX_FRAME:
            # On Linux this means the card joined frames together (GRO or LRO): see the top.
            return self.drop("a frame longer than %d bytes" % MAX_FRAME)
        dst, src = frame[:6], frame[6:12]
        etype = struct.unpack("!H", frame[12:14])[0]
        if dst != ROUTER_MAC and not dst[0] & 1:
            return  # for another machine on the wire
        if src[0] & 1:
            return self.drop("a frame from a multicast address")
        body = memoryview(frame)[14:]
        if etype == ETH_ARP and self.ipv4:
            self.arp(src, body)
        elif etype == ETH_IPV4 and self.ipv4:
            self.ip4(src, body)
        elif etype == ETH_IPV6 and self.ipv6:
            self.ip6(src, body)
        else:
            self.drop("EtherType 0x%04x" % etype)

    def arp(self, src_mac, p):
        """ARP (RFC 826): who has an IPv4 address."""
        if len(p) < 28:
            return self.drop("a short ARP message")
        if struct.unpack("!HHBB", p[:6]) != (1, ETH_IPV4, 6, 4):
            return self.drop("ARP for something other than IPv4 on Ethernet")
        op = struct.unpack("!H", p[6:8])[0]
        sha, spa, tpa = bytes(p[8:14]), bytes(p[14:18]), bytes(p[24:28])
        if spa != ZERO4 and spa[:3] == NET4[:3]:
            self.neighbours[spa] = sha
        if op == 1 and tpa in self.ntp4:
            self.ether(sha, ETH_ARP, struct.pack("!HHBBH", 1, ETH_IPV4, 6, 4, 2) +
                       ROUTER_MAC + tpa + sha + spa)

    def ip4(self, src_mac, p):
        if len(p) < 20:
            return self.drop("a short IPv4 header")
        vihl, _, total, _, frag, _, proto = struct.unpack("!BBHHHBB", p[:10])
        ihl = (vihl & 15) * 4
        if vihl >> 4 != 4 or ihl < 20 or total < ihl or total > len(p):
            return self.drop("an IPv4 header that doesn't add up")
        if checksum(p[:ihl]) != 0:
            return self.drop("a bad IPv4 header checksum")
        if frag & 0x3FFF:
            return self.drop("an IPv4 fragment (the router reassembles nothing)")
        src, dst = bytes(p[12:16]), bytes(p[16:20])
        if dst not in (ROUTER4, BROADCAST4, SUBNET_BROADCAST4) and dst not in self.ntp4:
            return self.drop("IPv4 for an address the router doesn't have")
        if src[0] >= 224 or src == SUBNET_BROADCAST4:
            return self.drop("IPv4 from a multicast or broadcast address")
        if src != ZERO4 and src[:3] == NET4[:3]:
            self.neighbours[src] = src_mac
        body = p[ihl:total]
        if proto == PROTO_ICMP:
            self.icmp4(src, dst, body)
        elif proto == PROTO_UDP:
            self.udp(4, src_mac, src, dst, body, p[:total])
        elif proto == PROTO_TCP:
            if dst == ROUTER4:
                self.tcp(4, src, dst, body)
        else:
            self.drop("IP protocol %d" % proto)

    def icmp4(self, src, dst, p):
        if len(p) < 8 or checksum(p) != 0:
            return self.drop("a bad ICMP message")
        if p[0] == 8 and p[1] == 0 and dst == ROUTER4:  # an echo request: "ping"
            reply = bytearray(p)
            reply[0] = 0
            struct.pack_into("!H", reply, 2, 0)
            struct.pack_into("!H", reply, 2, checksum(reply))
            self.send_ip(4, ROUTER4, src, PROTO_ICMP, reply)

    def ip6(self, src_mac, p):
        if len(p) < 40:
            return self.drop("a short IPv6 header")
        if p[0] >> 4 != 6:
            return self.drop("an IPv6 frame that isn't version 6")
        length, nh, hop = struct.unpack("!HBB", p[4:8])
        if 40 + length > len(p):
            return self.drop("an IPv6 packet longer than its frame")
        src, dst = bytes(p[8:24]), bytes(p[24:40])
        if src[0] == 0xFF:
            return self.drop("IPv6 from a multicast address")
        if dst not in self.mine6:
            if dst[0] != 0xFF:
                self.drop("IPv6 for an address the router doesn't have")
            return
        body = p[40:40 + length]
        if nh == 0:  # hop-by-hop options, allowed only first (RFC 8200, 4.1); skipped
            if len(body) < 8 or len(body) < (body[1] + 1) * 8:
                return self.drop("a short IPv6 extension header")
            nh, body = body[0], body[(body[1] + 1) * 8:]
        if nh == 60:  # destination options: skipped
            if len(body) < 8 or len(body) < (body[1] + 1) * 8:
                return self.drop("a short IPv6 extension header")
            nh, body = body[0], body[(body[1] + 1) * 8:]
        if src != UNSPECIFIED6:
            self.neighbours[src] = src_mac
        if nh == PROTO_ICMP6:
            self.icmp6(src_mac, src, dst, hop, body)
        elif nh == PROTO_UDP:
            self.udp(6, src_mac, src, dst, body, p[:40 + length])
        elif nh == PROTO_TCP:
            if dst in (ROUTER6, ROUTER_LL):
                self.tcp(6, src, dst, body)
        else:
            self.drop("IPv6 next header %d" % nh)

    def icmp6(self, src_mac, src, dst, hop, p):
        if len(p) < 8 or checksum(pseudo_header(src, dst, PROTO_ICMP6, len(p)) + p) != 0:
            return self.drop("a bad ICMPv6 message")
        kind, code = p[0], p[1]
        if kind == 128 and code == 0:  # echo request
            reply = bytearray(p)
            reply[0] = 129
            frm = dst if dst in (ROUTER6, ROUTER_LL) else ROUTER_LL
            if src == UNSPECIFIED6:
                return
            self.send_ip(6, frm, src, PROTO_ICMP6, reply, checksummed=2)
        elif kind in (133, 135, 136):
            # Neighbour discovery's messages must have come from the link itself: a router
            # would have lowered the hop limit from 255 (RFC 4861, 6.1 and 7.1).
            if hop != 255 or code != 0:
                return self.drop("neighbour discovery with a hop limit below 255")
            opts = self.nd_options(p[24 if kind != 133 else 8:])
            if opts is None:
                return self.drop("neighbour discovery options that don't add up")
            if kind == 133:  # a router solicitation
                if src == UNSPECIFIED6:
                    if 1 in opts:
                        return self.drop("a router solicitation from :: naming its address")
                    self.send_ra(ALL_NODES, None)
                else:
                    self.send_ra(src, opts.get(1, src_mac))
            elif kind == 135:  # a neighbour solicitation
                if len(p) < 24:
                    return self.drop("a short neighbour solicitation")
                target = bytes(p[8:24])
                if target not in (ROUTER6, ROUTER_LL):
                    return
                if src == UNSPECIFIED6:  # duplicate address detection: say it's ours
                    self.send_na(ALL_NODES, target, solicited=False, mac=None)
                else:
                    if 1 in opts:
                        self.neighbours[src] = opts[1]
                    self.send_na(src, target, solicited=True, mac=opts.get(1, src_mac))
            elif kind == 136 and len(p) >= 24 and 2 in opts:
                self.neighbours[bytes(p[8:24])] = opts[2]

    @staticmethod
    def nd_options(p):
        """Neighbour discovery's options as {type: link-layer address}, keeping only the two
        address options; None if any option is empty or runs past the end (RFC 4861, 4.6)."""
        opts, at = {}, 0
        while at < len(p):
            if at + 2 > len(p) or p[at + 1] == 0 or at + p[at + 1] * 8 > len(p):
                return None
            if p[at] in (1, 2) and p[at + 1] == 1:
                opts[p[at]] = bytes(p[at + 2:at + 8])
            at += p[at + 1] * 8
        return opts

    def send_ra(self, dst, mac):
        """A router advertisement (RFC 4861, 4.2): the prefix to make addresses from (SLAAC,
        RFC 4862), the link's MTU, and the DNS server and search domain (RFC 8106)."""
        msg = struct.pack("!BBHBBHII", 134, 0, 0, 64, 0, 1800, 0, 0)
        msg += struct.pack("!BB", 1, 1) + ROUTER_MAC
        msg += struct.pack("!BBHI", 5, 1, 0, MTU)
        msg += struct.pack("!BBBBIII", 3, 4, 64, 0xC0, 86400, 14400, 0) + PREFIX6
        msg += struct.pack("!BBHI", 25, 3, 0, 1800) + ROUTER6
        domain = b"".join(bytes([len(x)]) + x for x in labels_of(DOMAIN)) + b"\0"
        domain += b"\0" * (-(8 + len(domain)) % 8)
        msg += struct.pack("!BBHI", 31, (8 + len(domain)) // 8, 0, 1800) + domain
        self.send_ip(6, ROUTER_LL, dst, PROTO_ICMP6, msg, mac=mac, hop=255, checksummed=2)

    def send_na(self, dst, target, solicited, mac):
        flags = 0x80000000 | 0x20000000 | (0x40000000 if solicited else 0)  # R, O and S
        msg = struct.pack("!BBHI", 136, 0, 0, flags) + target
        msg += struct.pack("!BB", 2, 1) + ROUTER_MAC
        self.send_ip(6, target, dst, PROTO_ICMP6, msg, mac=mac, hop=255, checksummed=2)

    def udp(self, family, src_mac, src, dst, p, packet):
        if len(p) < 8:
            return self.drop("a short UDP header")
        sport, dport, length, csum = struct.unpack("!HHHH", p[:8])
        if length < 8 or length > len(p):
            return self.drop("a UDP length that doesn't add up")
        p = p[:length]
        if csum == 0 and family == 6:
            return self.drop("IPv6 UDP without a checksum")  # RFC 8200, 8.1
        if csum and checksum(pseudo_header(src, dst, PROTO_UDP, length) + p) != 0:
            return self.drop("a bad UDP checksum")
        data = bytes(p[8:])
        if dport == 67 and family == 4:
            self.dhcp(src_mac, data)
        elif dport == 53 and dst in (ROUTER4, ROUTER6, ROUTER_LL):
            msg, said = dns_answer(self.zone, data, 512)
            self.log("DNS from %s: %s" % (text_ip(src), said))
            if self.hostile and self.hostile.dns_armed and b"\x04slow" in data[12:]:
                self.hostile.dns_question(family, src, dst, sport, data, msg)
            elif msg is not None:
                self.send_udp(family, dst, src, 53, sport, msg)
        elif dport == HOSTILE_PORT and self.hostile and dst in (ROUTER4, ROUTER6, ROUTER_LL):
            self.hostile.request(family, src, dst, sport, data.decode("ascii", "replace"))
        elif dport in (123, NTS_PORT) and (dst in (ROUTER4, ROUTER6, ROUTER_LL) or dst in self.ntp4):
            self.ntp(family, src, dst, sport, dport, data)
        elif dst in (ROUTER4, ROUTER6, ROUTER_LL):
            self.port_unreachable(family, src, dst, packet)

    def port_unreachable(self, family, src, dst, packet):
        """ICMP's "port unreachable", quoting the packet that caused it: its IP header and
        first 8 bytes for IPv4 (RFC 792), as much as fits for IPv6 (RFC 4443, 3.1)."""
        if family == 4:
            quoted = bytes(packet[:(packet[0] & 15) * 4 + 8])
            msg = bytearray(struct.pack("!BBHI", 3, 3, 0, 0) + quoted)
            struct.pack_into("!H", msg, 2, checksum(msg))
            self.send_ip(4, dst, src, PROTO_ICMP, msg)
        else:
            quoted = bytes(packet[:MTU - 48])
            self.send_ip(6, dst, src, PROTO_ICMP6, struct.pack("!BBHI", 1, 4, 0, 0) + quoted,
                         checksummed=2)

    def ntp(self, family, src, dst, sport, dport, m):
        """An NTP server's answer (RFC 5905): the request's own send time back as the
        "origin", and our clock as it received and as it answered."""
        if len(m) < 48:
            return self.drop("a short NTP message")
        version, mode = (m[0] >> 3) & 7, m[0] & 7
        if mode != 3 or not 1 <= version <= 4:
            return self.drop("an NTP message that isn't a client's request")
        stamp = self.ntp_time()
        reply = struct.pack("!BBBbII4s", version << 3 | 4, 1, m[2], -20, 0, 16, b"TEST")
        reply += stamp + m[40:48] + stamp + stamp
        self.log("NTP from %s" % text_ip(src))
        if len(m) > 48:
            reply = nts_answer(reply, m, self.log)
            if reply is None:
                return
        self.send_udp(family, dst, src, dport, sport, reply)

    def ntp_time(self):
        t = self.wall() + self.ntp_offset + 2208988800  # NTP counts from 1900
        secs = int(t)
        return struct.pack("!II", secs & 0xFFFFFFFF, int((t - secs) * (1 << 32)) & 0xFFFFFFFF)

    # DHCP.
    def dhcp(self, src_mac, m):
        if len(m) < 240:
            return self.drop("a short DHCP message")
        op, htype, hlen, _, xid, _, flags = struct.unpack("!BBBBIHH", m[:12])
        ciaddr, chaddr = m[12:16], m[28:34]
        if op != 1 or htype != 1 or hlen != 6 or m[236:240] != DHCP_MAGIC:
            return self.drop("a DHCP message that isn't an Ethernet client's")
        opts = dhcp_options(m[240:])
        if opts is None or len(opts.get(53, b"")) != 1:
            return self.drop("DHCP options that don't add up")
        if 52 in opts:
            return self.drop("DHCP options in the file and server name fields")
        kind = opts[53][0]
        # A client is known by its client identifier if it sends one (RFC 2131, 4.2).
        key = b"id" + opts[61] if 61 in opts else b"hw" + chaddr
        lease = self.leases.get(key)
        requested = opts.get(50)
        server = opts.get(54)
        who = "%s %s" % (":".join("%02x" % b for b in chaddr), DHCP_NAMES.get(kind, kind))

        if kind == DHCPDISCOVER:
            addr = self.pick(key, requested)
            if addr is None:
                return self.log("DHCP %s: no address free" % who)
            if lease is None or lease.addr != addr:
                self.leases[key] = lease = Lease(addr, chaddr, self.now + 60, False)
            elif not lease.bound:
                lease.expires = self.now + 60
            self.log("DHCP %s: offering %s" % (who, text4(addr)))
            self.dhcp_reply(DHCPOFFER, xid, flags, ZERO4, addr, chaddr)
        elif kind == DHCPREQUEST:
            if server is not None:  # SELECTING: answering an offer
                if server != ROUTER4:
                    if lease and not lease.bound:
                        del self.leases[key]
                    return
                if lease and requested == lease.addr:
                    return self.ack(who, lease, xid, flags, ZERO4, chaddr)
                return self.nak(who, xid, flags, chaddr)
            if requested is not None:  # INIT-REBOOT: checking an address it had
                if requested[:3] != NET4[:3]:
                    return self.nak(who, xid, flags, chaddr)
                if lease is None:
                    return  # no record of it: stay silent (RFC 2131, 4.3.2)
                if lease.addr == requested:
                    return self.ack(who, lease, xid, flags, ZERO4, chaddr)
                return self.nak(who, xid, flags, chaddr)
            if ciaddr != ZERO4:  # RENEWING or REBINDING
                if lease and lease.addr == ciaddr:
                    return self.ack(who, lease, xid, flags, ciaddr, chaddr)
                if lease:
                    return self.nak(who, xid, flags, chaddr)
                return
            self.drop("a DHCP request asking for nothing")
        elif kind == DHCPDECLINE:
            if requested and lease and lease.addr == requested:
                self.declined[requested] = self.now + 600
                del self.leases[key]
                self.log("DHCP %s: %s is in use by someone else" % (who, text4(requested)))
        elif kind == DHCPRELEASE:
            if lease and lease.addr == ciaddr:
                del self.leases[key]
                self.log("DHCP %s: released %s" % (who, text4(ciaddr)))
        elif kind == DHCPINFORM:
            self.log("DHCP %s" % who)
            self.dhcp_reply(DHCPACK, xid, flags, ciaddr, ZERO4, chaddr, lease=False)

    def pick(self, key, requested):
        lease = self.leases.get(key)
        if lease:
            return lease.addr
        if requested and len(requested) == 4 and self.free(requested):
            return requested
        for i in POOL:
            if self.free(NET4[:3] + bytes([i])):
                return NET4[:3] + bytes([i])
        return None

    def free(self, addr):
        if addr[:3] != NET4[:3] or addr[3] not in POOL:
            return False
        if self.declined.get(addr, 0) > self.now:
            return False
        for k, l in list(self.leases.items()):
            if l.addr == addr:
                if l.expires > self.now:
                    return False
                del self.leases[k]
        return True

    def ack(self, who, lease, xid, flags, ciaddr, chaddr):
        lease.bound, lease.expires = True, self.now + self.lease_time
        self.log("DHCP %s: %s is theirs for %d s" % (who, text4(lease.addr), self.lease_time))
        self.dhcp_reply(DHCPACK, xid, flags, ciaddr, lease.addr, chaddr)

    def nak(self, who, xid, flags, chaddr):
        self.log("DHCP %s: refused" % who)
        self.dhcp_reply(DHCPNAK, xid, flags, ZERO4, ZERO4, chaddr)

    def dhcp_reply(self, kind, xid, flags, ciaddr, yiaddr, chaddr, lease=True):
        opts = [(53, bytes([kind])), (54, ROUTER4)]
        if kind != DHCPNAK:
            if lease:
                t = self.lease_time
                opts += [(51, struct.pack("!I", t)), (58, struct.pack("!I", t // 2)),
                         (59, struct.pack("!I", t * 7 // 8))]
            opts += [(1, MASK4), (3, ROUTER4), (6, ROUTER4), (15, DOMAIN.encode()),
                     (28, SUBNET_BROADCAST4), (42, b"".join(self.ntp4))]
        body = struct.pack("!BBBBIHH", 2, 1, 6, 0, xid, 0, flags) + ciaddr + yiaddr + \
            ZERO4 + ZERO4 + chaddr + b"\0" * 10 + b"\0" * 192 + DHCP_MAGIC
        body += b"".join(bytes([c, len(v)]) + v for c, v in opts) + b"\xff"
        body += b"\0" * max(0, 300 - len(body))  # BOOTP's smallest message
        # Where the answer goes (RFC 2131, 4.1): a refusal to everyone; to a client that has
        # its address, there; to one asking for a broadcast, broadcast; else straight to its
        # hardware address at the address offered.
        if kind == DHCPNAK:
            dst, mac = BROADCAST4, BROADCAST_MAC
        elif ciaddr != ZERO4:
            dst, mac = ciaddr, chaddr
        elif flags & 0x8000:
            dst, mac = BROADCAST4, BROADCAST_MAC
        else:
            dst, mac = yiaddr, chaddr
        self.send_udp(4, ROUTER4, dst, 67, 68, body, mac=bytes(mac))

    # TCP.
    def tcp(self, family, src, dst, p):
        if len(p) < 20:
            return self.drop("a short TCP header")
        sport, dport, seq, ack, offflags, win = struct.unpack("!HHIIHH", p[:16])
        off, flags = (offflags >> 12) * 4, offflags & 0x3F
        if off < 20 or off > len(p):
            return self.drop("a TCP header length that doesn't add up")
        if checksum(pseudo_header(src, dst, PROTO_TCP, len(p)) + p) != 0:
            return self.drop("a bad TCP checksum")
        data = p[off:]
        key = (family, src, sport, dst, dport)
        conn = self.conns.get(key)
        if conn is not None:
            return conn.segment(seq, ack, flags, win, data)
        if flags & RST:
            return
        if flags & ACK:
            return self.send_reset(family, dst, src, dport, sport, ack, None)
        if not flags & SYN or dport not in LISTENERS or len(self.conns) >= MAX_CONNECTIONS:
            span = len(data) + (1 if flags & SYN else 0) + (1 if flags & FIN else 0)
            return self.send_reset(family, dst, src, dport, sport, 0, seq + span)
        opts = self.tcp_options(p[20:off])
        if opts is None:
            return self.drop("TCP options that don't add up")
        conn = Connection(self, family, dst, dport, src, sport, seq, opts, LISTENERS[dport])
        self.conns[key] = conn
        self.log("%s: opened" % conn.name)
        conn.syn_ack()

    @staticmethod
    def tcp_options(p):
        opts, at = {}, 0
        while at < len(p):
            if p[at] == 0:
                break
            if p[at] == 1:
                at += 1
                continue
            if at + 2 > len(p) or p[at + 1] < 2 or at + p[at + 1] > len(p):
                return None
            opts[p[at]] = bytes(p[at + 2:at + p[at + 1]])
            at += p[at + 1]
        return opts


# ------------------------------------------------------------------------------------------
# Where frames come from.

class StreamLink:
    """QEMU's `-netdev stream`: a Unix socket carrying each frame after its length."""

    def __init__(self, path, log):
        self.path, self.log = path, log
        if os.path.exists(path):
            os.unlink(path)
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(path)
        self.server.listen(1)
        self.client, self.buf = None, b""

    def sockets(self):
        return [self.server] + ([self.client] if self.client else [])

    def readable(self, sock, deliver):
        if sock is self.server:
            client, _ = self.server.accept()
            if self.client:
                self.client.close()
            self.client, self.buf = client, b""
            self.log("a machine connected")
            return
        data = sock.recv(1 << 16)
        if not data:
            self.log("the machine went away")
            self.client.close()
            self.client = None
            return
        self.buf += data
        while len(self.buf) >= 4:
            n = struct.unpack("!I", self.buf[:4])[0]
            if n > 65536:
                self.log("a frame of %d bytes: closing the connection" % n)
                self.client.close()
                self.client = None
                return
            if len(self.buf) < 4 + n:
                break
            frame, self.buf = self.buf[4:4 + n], self.buf[4 + n:]
            deliver(frame)

    def send(self, frame):
        if self.client:
            try:
                self.client.sendall(struct.pack("!I", len(frame)) + frame)
            except OSError:
                pass

    def close(self):
        self.server.close()
        if os.path.exists(self.path):
            os.unlink(self.path)


class RawLink:
    """A real Ethernet port, through Linux's packet sockets. The port is put in promiscuous
    mode, because frames for the router are addressed to its own made-up hardware address."""

    SOL_PACKET, PACKET_ADD_MEMBERSHIP, PACKET_MR_PROMISC = 263, 1, 1

    def __init__(self, iface, log):
        self.sock = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(0x0003))
        self.sock.bind((iface, 0))
        mreq = struct.pack("iHH8s", socket.if_nametoindex(iface), self.PACKET_MR_PROMISC, 0,
                           b"")
        self.sock.setsockopt(self.SOL_PACKET, self.PACKET_ADD_MEMBERSHIP, mreq)
        log("listening on %s" % iface)

    def sockets(self):
        return [self.sock]

    def readable(self, sock, deliver):
        frame, addr = sock.recvfrom(1 << 16)
        if addr[2] != socket.PACKET_OUTGOING:  # not what this computer itself sent
            deliver(frame)

    def send(self, frame):
        try:
            self.sock.send(frame)
        except OSError:
            pass

    def close(self):
        self.sock.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    where = ap.add_mutually_exclusive_group(required=True)
    where.add_argument("--stream", metavar="PATH", help="a Unix socket for QEMU")
    where.add_argument("--raw", metavar="IFACE", help="a real Ethernet port (root)")
    ap.add_argument("--no-ipv4", action="store_true")
    ap.add_argument("--no-ipv6", action="store_true")
    ap.add_argument("--lease", type=int, default=3600)
    ap.add_argument("--ntp-offset", type=float, default=0.0)
    ap.add_argument("--ra-interval", type=float, default=60.0)
    ap.add_argument("--ntp-servers", type=int, default=3, choices=[1, 2, 3])
    ap.add_argument("--pcap", metavar="FILE", help="record every frame, both ways")
    tls_dir = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests", "data", "tls")
    ap.add_argument("--tls-cert", default=os.path.join(tls_dir, "server.pem"))
    ap.add_argument("--tls-key", default=os.path.join(tls_dir, "server.key"))
    ap.add_argument("--hostile", action="store_true",
                    help="carry out the attacks the machine asks for (see the top)")
    args = ap.parse_args()
    if args.no_ipv4 and args.no_ipv6:
        ap.error("a network needs IPv4 or IPv6")

    start = time.monotonic()
    # Being told to stop (as tests and QEMU's runner do) ends the program the way Ctrl-C
    # does, so the socket file is removed on the way out.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

    def log(line):
        print("testnet %9.3f: %s" % (time.monotonic() - start, line), flush=True)

    enable_tls(args.tls_cert, args.tls_key, log)
    link = StreamLink(args.stream, log) if args.stream else RawLink(args.raw, log)
    send, deliver = link.send, None
    if args.pcap:
        # The classic pcap format: a file header (magic, version 2.4, no time zone, accuracy 0,
        # frames up to 65535 bytes, Ethernet), then each frame after its time and lengths.
        pcap = open(args.pcap, "wb")
        pcap.write(struct.pack("<IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 65535, 1))

        def record(frame):
            t = time.time()
            pcap.write(struct.pack("<IIII", int(t), int(t % 1 * 1e6), len(frame), len(frame)))
            pcap.write(frame)
            pcap.flush()

        def send(frame, out=link.send):
            record(frame)
            out(frame)

        deliver = record
    router = Router(send, ipv4=not args.no_ipv4, ipv6=not args.no_ipv6,
                    lease=args.lease, ntp_offset=args.ntp_offset,
                    ra_interval=args.ra_interval, log=log, ntp_servers=args.ntp_servers,
                    hostile=args.hostile)
    sel = selectors.DefaultSelector()
    watched = set()
    log("the router is 192.168.77.1 and fd77::1%s%s" % (
        "; no IPv4" if args.no_ipv4 else "", "; no IPv6" if args.no_ipv6 else ""))
    try:
        while True:
            now = time.monotonic()
            due = router.poll(now)
            socks = set(link.sockets())
            for s in watched - socks:
                sel.unregister(s)
            for s in socks - watched:
                sel.register(s, selectors.EVENT_READ)
            watched = socks
            for key, _ in sel.select(None if due is None else max(0.0, due - now)):
                link.readable(key.fileobj, lambda frame: (
                    deliver and deliver(frame), router.receive(frame, time.monotonic())))
    except KeyboardInterrupt:
        pass
    finally:
        link.close()


if __name__ == "__main__":
    main()

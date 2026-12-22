#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
"""Tests for tools/testnet.py, the test network's stand-in router (note 0043, section 2).

The first part drives the router directly, with a clock the test moves, from packets built
here byte by byte from the RFCs' layouts (not with testnet's own helpers), and reads its
answers the same way.

The second part, where the machine allows it (root through `sudo -n`, and `ip`, busybox,
`dig` and `curl`), joins testnet to Linux's own network stack in a network namespace of its
own and checks it against Linux's clients: busybox's DHCP client, `dig`, `curl`,
`ping`, and the kernel's own SLAAC; NTPsec's `ntpdig` for NTP. GitHub's runners allow it; Impala doesn't, and says so.

Usage: test_testnet.py            (both parts)
       test_testnet.py --linux    (the second part's inside; run as root by the first)
"""
import hashlib
import json
import os
import random
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import testnet  # noqa: E402

CLIENT_MAC = bytes.fromhex("525400123456")
OTHER_MAC = bytes.fromhex("525400abcdef")
ROUTER_MAC = bytes.fromhex("025042520001")
R4 = socket.inet_aton("192.168.77.1")
R6 = socket.inet_pton(socket.AF_INET6, "fd77::1")
RLL = socket.inet_pton(socket.AF_INET6, "fe80::50:42ff:fe52:1")
C6 = socket.inet_pton(socket.AF_INET6, "fd77::5054:ff:fe12:3456")
CLL = socket.inet_pton(socket.AF_INET6, "fe80::5054:ff:fe12:3456")


def csum(data):
    """RFC 1071, written again here rather than borrowed from testnet."""
    data = bytes(data)
    if len(data) & 1:
        data += b"\0"
    s = 0
    for i in range(0, len(data), 2):
        s += (data[i] << 8) | data[i + 1]
    s = (s & 0xFFFF) + (s >> 16)
    s = (s & 0xFFFF) + (s >> 16)
    return ~s & 0xFFFF


def pseudo(src, dst, proto, n):
    if len(src) == 4:
        return src + dst + bytes([0, proto]) + n.to_bytes(2, "big")
    return src + dst + n.to_bytes(4, "big") + bytes([0, 0, 0, proto])


class Wire:
    """The router with a clock the test moves, and the frames it sends collected."""

    def __init__(self, **kw):
        self.sent = []
        self.now = 1000.0
        self.lines = []
        kw.setdefault("ra_interval", 1e9)  # announcements only in the test about them
        self.router = testnet.Router(self.sent.append, log=self.lines.append, seed=1,
                                     wall=lambda: 1_800_000_000.25, **kw)
        self.router.poll(self.now)
        self.sent.clear()

    def put(self, frame):
        self.router.receive(frame, self.now)

    def take(self):
        out, self.sent[:] = list(self.sent), []
        return out

    def tick(self, seconds):
        self.now += seconds
        self.router.poll(self.now)


# Building packets.
def eth(dst, etype, payload, src=CLIENT_MAC):
    return dst + src + etype.to_bytes(2, "big") + payload


def ip4(src, dst, proto, payload, ident=1, frag=0x4000):
    h = bytearray(struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), ident, frag, 64,
                              proto, 0, src, dst))
    h[10:12] = csum(h).to_bytes(2, "big")
    return bytes(h) + payload


def ip6(src, dst, nh, payload, hop=64):
    return struct.pack("!IHBB", 0x60000000, len(payload), nh, hop) + src + dst + payload


def udp(src, dst, sport, dport, data):
    seg = bytearray(struct.pack("!HHHH", sport, dport, 8 + len(data), 0) + data)
    c = csum(pseudo(src, dst, 17, len(seg)) + seg) or 0xFFFF
    seg[6:8] = c.to_bytes(2, "big")
    return bytes(seg)


def icmp6(src, dst, body):
    m = bytearray(body)
    m[2:4] = csum(pseudo(src, dst, 58, len(m)) + m).to_bytes(2, "big")
    return bytes(m)


def tcp(src, dst, sport, dport, seq, ack, flags, data=b"", win=65535, opts=b""):
    seg = bytearray(struct.pack("!HHIIHHHH", sport, dport, seq, ack,
                                ((20 + len(opts)) // 4) << 12 | flags, win, 0, 0) + opts + data)
    seg[16:18] = csum(pseudo(src, dst, 6, len(seg)) + seg).to_bytes(2, "big")
    return bytes(seg)


def udp4_frame(src, dst, sport, dport, data, dmac=ROUTER_MAC, smac=CLIENT_MAC):
    return eth(dmac, 0x0800, ip4(src, dst, 17, udp(src, dst, sport, dport, data)), smac)


# Reading the router's frames.
def parse(frame):
    """{'dmac', 'type', and for IP: 'src', 'dst', 'proto', 'hop', 'l4'} with every checksum
    checked."""
    d = {"dmac": frame[:6], "smac": frame[6:12], "type": int.from_bytes(frame[12:14], "big")}
    assert d["smac"] == ROUTER_MAC
    p = frame[14:]
    if d["type"] == 0x0800:
        assert p[0] == 0x45 and csum(p[:20]) == 0, "IPv4 header"
        n = int.from_bytes(p[2:4], "big")
        assert n == len(p), "IPv4 length"
        d.update(src=p[12:16], dst=p[16:20], proto=p[9], hop=p[8], l4=p[20:n])
    elif d["type"] == 0x86DD:
        n = int.from_bytes(p[4:6], "big")
        assert 40 + n == len(p), "IPv6 length"
        d.update(src=p[8:24], dst=p[24:40], proto=p[6], hop=p[7], l4=p[40:])
    else:
        d["body"] = p
        return d
    if d["proto"] in (6, 17, 58):
        assert csum(pseudo(d["src"], d["dst"], d["proto"], len(d["l4"])) + d["l4"]) == 0, \
            "checksum of protocol %d" % d["proto"]
        # A checksum adds up wherever it is put, so check it's in its own field too.
        at = {6: 16, 17: 6, 58: 2}[d["proto"]]
        l4 = bytearray(d["l4"])
        l4[at:at + 2] = b"\0\0"
        c = csum(pseudo(d["src"], d["dst"], d["proto"], len(l4)) + l4)
        assert d["l4"][at:at + 2] == (c or (0xFFFF if d["proto"] == 17 else 0)).to_bytes(
            2, "big"), "the checksum in its place, protocol %d" % d["proto"]
    elif d["proto"] == 1:
        assert csum(d["l4"]) == 0, "ICMP checksum"
    return d


def only(frames):
    assert len(frames) == 1, "expected one frame, got %d" % len(frames)
    return parse(frames[0])


# ------------------------------------------------------------------------------------------
# ARP and ping.

def test_arp():
    w = Wire()
    me = socket.inet_aton("192.168.77.50")
    req = struct.pack("!HHBBH", 1, 0x0800, 6, 4, 1) + CLIENT_MAC + me + b"\0" * 6 + R4
    w.put(eth(b"\xff" * 6, 0x0806, req))
    d = only(w.take())
    assert d["dmac"] == CLIENT_MAC and d["type"] == 0x0806
    b = d["body"]
    assert struct.unpack("!HHBBH", b[:8]) == (1, 0x0800, 6, 4, 2)
    assert b[8:14] == ROUTER_MAC and b[14:18] == R4 and b[18:24] == CLIENT_MAC and \
        b[24:28] == me
    # The two extra NTP addresses are the router's too.
    for n in (2, 3):
        w.put(eth(b"\xff" * 6, 0x0806, req[:24] + socket.inet_aton("192.168.77.%d" % n)))
        b = only(w.take())["body"]
        assert b[8:14] == ROUTER_MAC and b[14:18] == socket.inet_aton("192.168.77.%d" % n)
    # Asking about anyone else gets no answer.
    w.put(eth(b"\xff" * 6, 0x0806, req[:24] + socket.inet_aton("192.168.77.9")))
    assert not w.take()


def test_ping():
    w = Wire()
    me = socket.inet_aton("192.168.77.50")
    echo = bytearray(b"\x08\x00\0\0\x12\x34\x00\x01" + b"ping data")
    echo[2:4] = csum(echo).to_bytes(2, "big")
    w.put(eth(ROUTER_MAC, 0x0800, ip4(me, R4, 1, bytes(echo))))
    d = only(w.take())
    assert d["dst"] == me and d["src"] == R4 and d["dmac"] == CLIENT_MAC
    assert d["l4"][0] == 0 and d["l4"][4:] == echo[4:]
    # A bad checksum is dropped, and counted.
    echo[2] ^= 1
    w.put(eth(ROUTER_MAC, 0x0800, ip4(me, R4, 1, bytes(echo))))
    assert not w.take() and w.router.drops["a bad ICMP message"] == 1
    # So is a fragment.
    w.put(eth(ROUTER_MAC, 0x0800, ip4(me, R4, 1, bytes(echo), frag=0x2000)))
    assert not w.take()

    body = b"\x80\x00\0\0\x00\x07\x00\x01" + b"six"
    w.put(eth(ROUTER_MAC, 0x86DD, ip6(C6, R6, 58, icmp6(C6, R6, body))))
    d = only(w.take())
    assert d["src"] == R6 and d["dst"] == C6 and d["l4"][0] == 129 and d["l4"][4:] == body[4:]


# ------------------------------------------------------------------------------------------
# DHCP.

def dhcp_msg(kind, xid, mac=CLIENT_MAC, ciaddr=b"\0" * 4, flags=0, opts=()):
    m = struct.pack("!BBBBIHH", 1, 1, 6, 0, xid, 0, flags) + ciaddr + b"\0" * 12 + mac + \
        b"\0" * 10 + b"\0" * 192 + b"\x63\x82\x53\x63" + bytes([53, 1, kind])
    for code, value in opts:
        m += bytes([code, len(value)]) + value
    return m + b"\xff"


def dhcp_out(d):
    assert d["proto"] == 17 and d["l4"][:4] == struct.pack("!HH", 67, 68)
    m = d["l4"][8:]
    assert m[0] == 2 and m[236:240] == b"\x63\x82\x53\x63"
    opts, i = {}, 240
    while m[i] != 255:
        opts[m[i]] = m[i + 2:i + 2 + m[i + 1]]
        i += 2 + m[i + 1]
    return d, m, opts


def dhcp_put(w, msg, src=b"\0" * 4, dst=b"\xff" * 4, mac=CLIENT_MAC):
    w.put(udp4_frame(src, dst, 68, 67, msg, dmac=b"\xff" * 6 if dst == b"\xff" * 4
                     else ROUTER_MAC, smac=mac))


def test_dhcp():
    w = Wire(lease=600)
    first = socket.inet_aton("192.168.77.100")
    # DISCOVER -> OFFER, sent to the client's hardware address (no broadcast flag).
    dhcp_put(w, dhcp_msg(1, 0x1111))
    d, m, o = dhcp_out(only(w.take()))
    assert o[53] == b"\x02" and m[16:20] == first and int.from_bytes(m[4:8], "big") == 0x1111
    assert d["dst"] == first and d["dmac"] == CLIENT_MAC
    assert o[54] == R4 and o[1] == b"\xff\xff\xff\0" and o[3] == R4 and o[6] == R4
    assert o[15] == b"test.pbr" and o[51] == (600).to_bytes(4, "big")
    assert o[42] == R4 + socket.inet_aton("192.168.77.2") + socket.inet_aton("192.168.77.3")
    assert o[58] == (300).to_bytes(4, "big") and o[59] == (525).to_bytes(4, "big")
    assert len(m) >= 300 - 8
    # REQUEST (selecting) -> ACK, broadcast when the client asks for it.
    dhcp_put(w, dhcp_msg(3, 0x1112, flags=0x8000, opts=[(50, first), (54, R4)]))
    d, m, o = dhcp_out(only(w.take()))
    assert o[53] == b"\x05" and m[16:20] == first and d["dst"] == b"\xff" * 4 and \
        d["dmac"] == b"\xff" * 6
    # A second machine gets the next address.
    dhcp_put(w, dhcp_msg(1, 0x2221, mac=OTHER_MAC), mac=OTHER_MAC)
    _, m, _ = dhcp_out(only(w.take()))
    assert m[16:20] == socket.inet_aton("192.168.77.101")
    # Renewing, unicast from the address it has -> ACK to that address.
    w.tick(300)
    dhcp_put(w, dhcp_msg(3, 0x1113, ciaddr=first), src=first, dst=R4)
    d, m, o = dhcp_out(only(w.take()))
    assert o[53] == b"\x05" and d["dst"] == first and m[12:16] == first
    # Rebooting and asking for an address it never had -> NAK, broadcast.
    dhcp_put(w, dhcp_msg(3, 0x1114, opts=[(50, socket.inet_aton("192.168.77.150"))]))
    d, _, o = dhcp_out(only(w.take()))
    assert o[53] == b"\x06" and d["dst"] == b"\xff" * 4
    # A machine the server has no record of gets silence (RFC 2131, 4.3.2).
    stranger = bytes.fromhex("525400000099")
    dhcp_put(w, dhcp_msg(3, 0x3333, mac=stranger, opts=[(50, first)]), mac=stranger)
    assert not w.take()
    # Choosing another server's offer forgets ours.
    dhcp_put(w, dhcp_msg(3, 0x2222, mac=OTHER_MAC,
                         opts=[(50, socket.inet_aton("192.168.77.101")),
                               (54, socket.inet_aton("192.168.77.2"))]), mac=OTHER_MAC)
    assert not w.take()
    # DECLINE: the address is in use by someone else, so it isn't offered for a while.
    dhcp_put(w, dhcp_msg(4, 0x1115, opts=[(50, first), (54, R4)]))
    assert not w.take()
    dhcp_put(w, dhcp_msg(1, 0x1116))
    _, m, _ = dhcp_out(only(w.take()))
    assert m[16:20] == socket.inet_aton("192.168.77.101")  # the other's offer was forgotten
    # Options that run off the end are dropped.
    dhcp_put(w, dhcp_msg(1, 0x1117)[:-1] + b"\x0c\x09ab")
    assert not w.take()


def test_dhcp_release_and_expiry():
    w = Wire(lease=100)
    first = socket.inet_aton("192.168.77.100")
    dhcp_put(w, dhcp_msg(1, 1))
    dhcp_put(w, dhcp_msg(3, 2, opts=[(50, first), (54, R4)]))
    w.take()
    dhcp_put(w, dhcp_msg(7, 3, ciaddr=first, opts=[(54, R4)]), src=first, dst=R4)
    dhcp_put(w, dhcp_msg(1, 4, mac=OTHER_MAC), mac=OTHER_MAC)
    _, m, _ = dhcp_out(only(w.take()))
    assert m[16:20] == first, "a released address is free again"
    w.tick(61)  # an offer not taken up is held for a minute
    dhcp_put(w, dhcp_msg(1, 5))
    _, m, _ = dhcp_out(only(w.take()))
    assert m[16:20] == first


# ------------------------------------------------------------------------------------------
# IPv6: router advertisements and neighbour discovery.

def nd_options(body):
    out, i = [], 0
    while i < len(body):
        assert body[i + 1], "an empty option"
        out.append((body[i], body[i + 2:i + body[i + 1] * 8]))
        i += body[i + 1] * 8
    assert i == len(body)
    return out


def check_ra(d):
    assert d["src"] == RLL and d["hop"] == 255 and d["l4"][0] == 134
    m = d["l4"]
    assert m[4] == 64 and int.from_bytes(m[6:8], "big") == 1800
    opts = dict(nd_options(m[16:]))
    assert opts[1] == ROUTER_MAC
    assert int.from_bytes(opts[5][2:6], "big") == 1500
    p = opts[3]
    assert p[0] == 64 and p[1] & 0xC0 == 0xC0 and p[14:30] == socket.inet_pton(
        socket.AF_INET6, "fd77::")
    assert opts[25][6:22] == R6
    assert opts[31][6:16] == b"\x04test\x03pbr\x00"


def test_router_advertisements():
    w = Wire(ra_interval=30)
    w.tick(30)
    d = only(w.take())
    assert d["dst"] == socket.inet_pton(socket.AF_INET6, "ff02::1")
    assert d["dmac"] == b"\x33\x33\x00\x00\x00\x01"
    check_ra(d)
    # A solicitation from an address gets an answer of its own.
    rs = b"\x85\x00\0\0\0\0\0\0" + b"\x01\x01" + CLIENT_MAC
    all_routers = socket.inet_pton(socket.AF_INET6, "ff02::2")
    w.put(eth(b"\x33\x33\0\0\0\x02", 0x86DD, ip6(CLL, all_routers, 58,
                                                   icmp6(CLL, all_routers, rs), hop=255)))
    d = only(w.take())
    assert d["dst"] == CLL and d["dmac"] == CLIENT_MAC
    check_ra(d)
    # One that came through a router (hop limit below 255) is ignored.
    w.put(eth(b"\x33\x33\0\0\0\x02", 0x86DD, ip6(CLL, all_routers, 58,
                                                   icmp6(CLL, all_routers, rs), hop=254)))
    assert not w.take()


def test_neighbour_discovery():
    w = Wire()
    snm = socket.inet_pton(socket.AF_INET6, "ff02::1:ff00:1")
    ns = b"\x87\x00\0\0\0\0\0\0" + R6 + b"\x01\x01" + CLIENT_MAC
    w.put(eth(b"\x33\x33\xff\x00\x00\x01", 0x86DD, ip6(C6, snm, 58, icmp6(C6, snm, ns),
                                                       hop=255)))
    d = only(w.take())
    m = d["l4"]
    assert d["dst"] == C6 and d["hop"] == 255 and m[0] == 136
    assert m[4] & 0xE0 == 0xE0 and m[8:24] == R6  # router, solicited, override
    assert dict(nd_options(m[24:]))[2] == ROUTER_MAC
    # Duplicate address detection for the router's own address: defended to all nodes.
    unspec = b"\0" * 16
    ns = b"\x87\x00\0\0\0\0\0\0" + R6
    w.put(eth(b"\x33\x33\xff\x00\x00\x01", 0x86DD, ip6(unspec, snm, 58,
                                                       icmp6(unspec, snm, ns), hop=255)))
    d = only(w.take())
    assert d["dst"] == socket.inet_pton(socket.AF_INET6, "ff02::1") and \
        not d["l4"][4] & 0x40
    # Someone else's address: no answer.
    ns = b"\x87\x00\0\0\0\0\0\0" + C6
    w.put(eth(b"\x33\x33\xff\x12\x34\x56", 0x86DD, ip6(unspec, snm, 58,
                                                       icmp6(unspec, snm, ns), hop=255)))
    assert not w.take()


# ------------------------------------------------------------------------------------------
# DNS.

def dns_query(name, qtype, ident=0x4242, edns=None, extra=b"", flags=0x0100):
    q = struct.pack("!6H", ident, flags, 1, 0, 0, 1 if edns else 0)
    for label in name.split("."):
        q += bytes([len(label)]) + label.encode()
    q += b"\0" + struct.pack("!HH", qtype, 1)
    if edns:
        q += b"\0" + struct.pack("!HHIH", 41, edns[0], edns[1] << 16, 0)
    return q + extra


def read_dns_name(m, i):
    labels, end, hops = [], None, 0
    while True:
        n = m[i]
        if n >= 0xC0:
            hops += 1
            assert hops < 20
            if end is None:
                end = i + 2
            i = ((n & 0x3F) << 8) | m[i + 1]
            continue
        if n == 0:
            return ".".join(labels), (end if end is not None else i + 1)
        labels.append(m[i + 1:i + 1 + n].decode())
        i += 1 + n


def dns_parse(m):
    ident, flags, qd, an, ns, ar = struct.unpack("!6H", m[:12])
    out = {"id": ident, "rcode": flags & 15, "tc": bool(flags & 0x200),
           "aa": bool(flags & 0x400), "qr": bool(flags & 0x8000), "q": [], "an": [],
           "ns": [], "ar": []}
    i = 12
    for _ in range(qd):
        name, i = read_dns_name(m, i)
        out["q"].append((name, int.from_bytes(m[i:i + 2], "big")))
        i += 4
    for section, count in (("an", an), ("ns", ns), ("ar", ar)):
        for _ in range(count):
            name, i = read_dns_name(m, i)
            rtype, _, ttl, n = struct.unpack("!HHIH", m[i:i + 10])
            rdata = m[i + 10:i + 10 + n]
            if rtype == 5:
                rdata = read_dns_name(m, i + 10)[0]
            out[section].append((name, rtype, ttl, rdata))
            i += 10 + n
    assert i == len(m), "bytes after the message"
    return out


def ask(w, query, family=4):
    if family == 4:
        me = socket.inet_aton("192.168.77.100")
        w.put(udp4_frame(me, R4, 5353, 53, query))
    else:
        w.put(eth(ROUTER_MAC, 0x86DD, ip6(C6, R6, 17, udp(C6, R6, 5353, 53, query))))
    frames = w.take()
    if not frames:
        return None
    d = only(frames)
    assert d["l4"][:4] == struct.pack("!HH", 53, 5353)
    return dns_parse(d["l4"][8:])


def test_dns():
    w = Wire()
    a = ask(w, dns_query("wWw.TeSt.PbR", 1))
    assert a["qr"] and a["aa"] and a["rcode"] == 0 and a["id"] == 0x4242
    assert a["q"] == [("wWw.TeSt.PbR", 1)], "the question comes back as asked, case too"
    assert [(r[1], r[3]) for r in a["an"]] == [(1, socket.inet_aton("192.168.77.1"))]
    a = ask(w, dns_query("www.test.pbr", 28), family=6)
    assert [r[3] for r in a["an"]] == [R6]
    a = ask(w, dns_query("alias.test.pbr", 1))
    assert [(r[0], r[1]) for r in a["an"]] == [("alias.test.pbr", 5), ("www.test.pbr", 1)]
    assert a["an"][0][3] == "www.test.pbr"
    # A name that doesn't exist, and one without the type asked for: both carry the SOA.
    a = ask(w, dns_query("nothing.test.pbr", 1))
    assert a["rcode"] == 3 and not a["an"] and a["ns"][0][1] == 6
    a = ask(w, dns_query("v4.test.pbr", 28))
    assert a["rcode"] == 0 and not a["an"] and a["ns"][0][1] == 6 and a["ns"][0][2] == 60
    # Outside test.pbr: refused; there is no internet here.
    a = ask(w, dns_query("example.com", 1))
    assert a["rcode"] == 5 and not a["aa"]
    # Too big for 512 bytes: truncated, so the client asks over TCP.
    a = ask(w, dns_query("many.test.pbr", 1))
    assert a["tc"] and not a["an"]
    # With EDNS's larger size it fits, and the answer has its own OPT record.
    a = ask(w, dns_query("many.test.pbr", 1, edns=(4096, 0)))
    assert not a["tc"] and len(a["an"]) == 40 and a["ar"][0][1] == 41
    a = ask(w, dns_query("www.test.pbr", 1, edns=(4096, 1)))
    assert a["rcode"] == 0 and a["ar"][0][2] >> 24 == 1, "BADVERS is 16: 1 in the OPT's top"
    # Malformed: answers are dropped, a compression pointer in a question is FORMERR, so are
    # bytes after the end, and an unknown opcode is NOTIMP.
    assert ask(w, dns_query("www.test.pbr", 1, flags=0x8000)) is None
    a = ask(w, struct.pack("!6H", 7, 0, 1, 0, 0, 0) + b"\xc0\x0c\0\x01\0\x01")
    assert a["rcode"] == 1
    a = ask(w, dns_query("www.test.pbr", 1, extra=b"junk"))
    assert a["rcode"] == 1
    a = ask(w, dns_query("www.test.pbr", 1, flags=0x2000))
    assert a["rcode"] == 4
    # A label longer than 63 bytes.
    a = ask(w, struct.pack("!6H", 7, 0, 1, 0, 0, 0) + b"\x40" + b"a" * 64 + b"\0\0\x01\0\x01")
    assert a["rcode"] == 1


def test_dns_ipv6_only():
    w = Wire(ipv4=False)
    a = ask(w, dns_query("many.test.pbr", 28, edns=(1232, 0)), family=6)
    assert len(a["an"]) == 40 and all(r[1] == 28 for r in a["an"])
    a = ask(w, dns_query("www.test.pbr", 1), family=6)
    assert not a["an"]
    me = socket.inet_aton("192.168.77.100")
    w.put(udp4_frame(me, R4, 5353, 53, dns_query("www.test.pbr", 1)))
    assert not w.take(), "no IPv4 at all"


# ------------------------------------------------------------------------------------------
# NTP.

def test_ntp():
    w = Wire(ntp_offset=3600.5)
    me = socket.inet_aton("192.168.77.100")
    req = bytes([0x23]) + b"\0" * 39 + b"ORIGINTS"
    w.put(udp4_frame(me, R4, 40000, 123, req))
    d = only(w.take())
    m = d["l4"][8:]
    assert len(m) == 48 and m[0] == 0x24 and m[1] == 1  # version 4, server; stratum 1
    assert m[24:32] == b"ORIGINTS"
    secs = int.from_bytes(m[40:44], "big")
    frac = int.from_bytes(m[44:48], "big") / 2 ** 32
    assert secs - 2208988800 == 1_800_000_000 + 3600 and abs(frac - 0.75) < 1e-6
    # .2 and .3 answer NTP too (and are found by ARP), but nothing else.
    for n in (2, 3):
        extra = socket.inet_aton("192.168.77.%d" % n)
        w.put(udp4_frame(me, extra, 40000, 123, req))
        d = only(w.take())
        assert d["src"] == extra and d["l4"][8:][24:32] == b"ORIGINTS"
        w.put(udp4_frame(me, extra, 40000, 53, b"not DNS"))
        assert not w.take()
    # Not a client's request: no answer.
    w.put(udp4_frame(me, R4, 40000, 123, bytes([0x24]) + req[1:]))
    assert not w.take()


def test_port_unreachable():
    w = Wire()
    me = socket.inet_aton("192.168.77.100")
    w.put(udp4_frame(me, R4, 40000, 9999, b"anyone?"))
    d = only(w.take())
    assert d["proto"] == 1 and d["l4"][:2] == b"\x03\x03"
    quoted = d["l4"][8:]
    assert quoted[12:16] == me and quoted[20:24] == struct.pack("!HH", 40000, 9999)


# ------------------------------------------------------------------------------------------
# TCP and HTTP, over a link that loses and repeats segments.

class Client:
    """A small TCP client: in-order receiving only, which is all these tests need."""

    def __init__(self, w, port, family=4, loss=0.0, seed=0, window=65535, scale=7):
        self.w, self.port, self.family = w, port, family
        self.src = socket.inet_aton("192.168.77.100") if family == 4 else C6
        self.dst = R4 if family == 4 else R6
        self.sport = 40000 + port
        self.rng = random.Random(seed)
        self.loss = loss
        self.seq = 1000
        self.got = bytearray()
        self.fin = False
        self.reset = False
        self.window, self.scale = window, scale

    def put(self, flags, data=b"", opts=b"", seq=None):
        seg = tcp(self.src, self.dst, self.sport, self.port, self.seq if seq is None else seq,
                  getattr(self, "rcv", 0), flags, data, win=self.window, opts=opts)
        if self.family == 4:
            self.w.put(eth(ROUTER_MAC, 0x0800, ip4(self.src, self.dst, 6, seg)))
        else:
            self.w.put(eth(ROUTER_MAC, 0x86DD, ip6(self.src, self.dst, 6, seg)))

    def segments(self):
        out = []
        for f in self.w.take():
            d = parse(f)
            if d["proto"] != 6:
                continue
            s = d["l4"]
            sport, dport, seq, ack, off = struct.unpack("!HHIIH", s[:14])
            out.append((seq, ack, off & 0x3F, s[(off >> 12) * 4:], s))
        return out

    def connect(self):
        self.put(0x02, opts=struct.pack("!BBH", 2, 4, 1460) +
                 (b"\x01\x03\x03" + bytes([self.scale]) if self.scale is not None else b""))
        (seq, ack, flags, _, raw), = self.segments()
        assert flags == 0x12 and ack == self.seq + 1
        assert struct.unpack("!H", raw[22:24])[0] == (1460 if self.family == 4 else 1440)
        self.seq += 1
        self.rcv = seq + 1
        self.put(0x10)

    def run(self, request=b"", until_fin=True, limit=4000):
        if request:
            self.put(0x18, request)
            self.seq += len(request)
        for _ in range(limit):
            segs = self.segments()
            if not segs:
                if self.fin:
                    return
                self.w.tick(0.5)
                continue
            for seq, ack, flags, data, _ in segs:
                if flags & 0x04:
                    self.reset = True
                    return
                if self.rng.random() < self.loss:
                    continue  # lost on the way
                if seq == self.rcv and (data or flags & 0x01):
                    self.got += data
                    self.rcv = (self.rcv + len(data)) & 0xFFFFFFFF
                    if flags & 0x01:
                        self.rcv = (self.rcv + 1) & 0xFFFFFFFF
                        self.fin = True
                if data or flags & 0x01:
                    self.put(0x10)  # acknowledge what we have, in order
            if self.fin and not until_fin:
                return
        raise AssertionError("no end after %d rounds; got %d bytes" % (limit, len(self.got)))

    def close(self):
        self.put(0x11)
        self.seq += 1
        segs = self.segments()
        assert segs and segs[-1][1] == self.seq, "our FIN acknowledged"


def http_get(path, **kw):
    w = Wire()
    c = Client(w, 80, **kw)
    c.connect()
    c.run(b"GET " + path + b" HTTP/1.0\r\nHost: www.test.pbr\r\n\r\n")
    c.close()
    head, _, body = bytes(c.got).partition(b"\r\n\r\n")
    return w, head, body


def test_http():
    w, head, body = http_get(b"/hello.txt")
    assert head.startswith(b"HTTP/1.1 200 OK") and body == b"Hello from the test network.\n"
    assert b"Content-Length: 29" in head
    w.tick(5)
    assert not w.router.conns, "gone after TIME-WAIT"
    _, head, _ = http_get(b"/nothing")
    assert head.startswith(b"HTTP/1.1 404")
    _, head, _ = http_get(b"/moved")
    assert head.startswith(b"HTTP/1.1 302") and b"\r\nLocation: /1mb" in head


def test_http_big_page_through_loss():
    for family in (4, 6):
        w, head, body = http_get(b"/1mb", loss=0.05, seed=family, family=family)
        assert head.startswith(b"HTTP/1.1 200") and body == testnet.big_page(1 << 20), family
    page = testnet.big_page(10 << 20)
    assert len(page) == 10 << 20 and page[:16] == b"000000000000000\n" and \
        page[-16:] == b"%015x\n" % ((10 << 20) - 16)


def test_http_without_window_scaling():
    _, head, body = http_get(b"/1mb", scale=None)
    assert body == testnet.big_page(1 << 20)


def test_zero_window():
    w = Wire()
    c = Client(w, 7, window=0)
    c.connect()
    c.put(0x18, b"x" * 100)
    c.seq += 100
    segs = c.segments()
    assert all(not s[3] for s in segs), "nothing sent into a closed window"
    w.tick(1.1)
    probe = [s for s in c.segments() if s[3]]
    assert len(probe) == 1 and len(probe[0][3]) == 1, "a one-byte probe"
    c.window = 65535
    c.put(0x10)
    got = b"".join(s[3] for s in c.segments())
    assert got == b"x" * 99, "the rest once the window opens"
    # The probe byte wasn't taken (the window was shut), so it comes again with the rest
    # when the retransmission timer runs out (backed off to 2 s by then).
    w.tick(2.1)
    got = b"".join(s[3] for s in c.segments())
    assert got == b"x" * 100, got


def test_echo_and_dns_over_tcp():
    w = Wire()
    c = Client(w, 7)
    c.connect()
    data = bytes(range(256)) * 40
    for at in range(0, len(data), 1400):
        c.put(0x18, data[at:at + 1400])
        c.seq += len(data[at:at + 1400])
    c.put(0x11)  # and done: the echo closes after us
    c.seq += 1
    c.run()
    assert bytes(c.got) == data
    c = Client(w, 53)
    c.connect()
    q = dns_query("many.test.pbr", 1)
    c.put(0x18, struct.pack("!H", len(q)) + q)
    c.seq += len(q) + 2
    c.put(0x11)
    c.seq += 1
    c.run()
    a = dns_parse(bytes(c.got[2:]))
    assert len(a["an"]) == 40 and not a["tc"]


def test_tcp_resets():
    w = Wire()
    c = Client(w, 81)
    c.put(0x02)
    (seq, ack, flags, _, _), = c.segments()
    assert flags == 0x14 and ack == c.seq + 1, "a closed port answers RST+ACK"
    c = Client(w, 80)
    c.put(0x10)
    (seq, _, flags, _, _), = c.segments()
    assert flags == 0x04, "a stray ACK answers RST"
    # RFC 5961: a reset not exactly at the next sequence number is challenged, not believed.
    c = Client(w, 80)
    c.connect()
    c.put(0x04, seq=c.seq + 10)
    (_, ack, flags, _, _), = c.segments()
    assert flags == 0x10 and ack == c.seq and w.router.conns
    c.put(0x04)
    assert not c.segments() and not w.router.conns


# ------------------------------------------------------------------------------------------
# Hostile mode.

ME4 = socket.inet_aton("192.168.77.100")


def attack(w, text, family=4):
    """Asks for an attack from port 41000; answers the frames it sent besides the answer, and
    the answer's text."""
    if family == 4:
        w.put(udp4_frame(ME4, R4, 41000, 7777, text.encode()))
    else:
        w.put(eth(ROUTER_MAC, 0x86DD, ip6(C6, R6, 17, udp(C6, R6, 41000, 7777, text.encode()))))
    frames = w.take()
    assert frames, "no answer to %r" % text
    d = parse(frames[-1])
    assert d["proto"] == 17 and d["l4"][:4] == struct.pack("!HH", 7777, 41000)
    return frames[:-1], d["l4"][8:].decode()


def checksums_right(frame):
    """Whether every checksum in an IP frame adds up (parse's checks, without failing)."""
    try:
        parse(frame)
        return True
    except AssertionError:
        return False


def test_hostile_mode_only_when_asked():
    w = Wire()
    w.put(udp4_frame(ME4, R4, 41000, 7777, b"attack hello 5000"))
    d = only(w.take())
    assert d["proto"] == 1 and d["l4"][:2] == b"\x03\x03", "port 7777 closed without --hostile"
    w = Wire(hostile=True)
    assert attack(w, "attack hello 5000") == ([], "done hello")
    assert attack(w, "attack nothing 5000") == ([], "unknown nothing")
    assert attack(w, "hello") == ([], "what?")


def test_hostile_checksums():
    for family in (4, 6):
        w = Wire(hostile=True)
        frames, said = attack(w, "attack checksums 5000", family)
        assert said == "done checksums"
        assert len(frames) == (4 if family == 4 else 3)
        assert not any(checksums_right(f) for f in frames), "each one has a wrong checksum"


def reassemble(frames, family):
    """{identification: (pieces as (offset, bytes, more))} from IPv4 or IPv6 fragments."""
    out = {}
    for f in frames:
        p = f[14:]
        if family == 4:
            ident, frag = struct.unpack("!HH", p[4:8])
            n = int.from_bytes(p[2:4], "big")
            out.setdefault(ident, []).append(((frag & 0x1FFF) * 8, p[20:n], bool(frag & 0x2000)))
        else:
            assert p[6] == 44
            nh, _, off, ident = struct.unpack("!BBHI", p[40:48])
            assert nh == 17
            out.setdefault(ident, []).append(((off >> 3) * 8, p[48:], bool(off & 1)))
    return out


def test_hostile_fragments():
    for family in (4, 6):
        w = Wire(hostile=True)
        frames, said = attack(w, "attack fragments 5000", family)
        assert said == "done fragments"
        sets = list(reassemble(frames, family).values())
        assert len(sets) == 3
        whole, overlapping, far = sets
        # The first: three pieces out of order that join into one good datagram to port 5000.
        assert [o for o, _, _ in whole] == [1200, 0, 600] and not whole[0][2]
        seg = b"".join(b for _, b, _ in sorted(whole))
        src, dst = (R4, ME4) if family == 4 else (R6, C6)
        assert csum(pseudo(src, dst, 17, len(seg)) + seg) == 0
        assert seg[2:4] == struct.pack("!H", 5000)
        assert seg[8:].startswith(b"whole, from three fragments out of order: ")
        # The second overlaps; the third would end past 65535.
        (o1, b1, _), (o2, _, _) = overlapping
        assert o2 < o1 + len(b1)
        (o, b, more), = far
        assert o + len(b) + (20 if family == 4 else 0) > 65535 - 8 and more


def test_hostile_flood():
    w = Wire(hostile=True)
    frames, said = attack(w, "attack flood 5000")
    assert said == "done flood" and len(frames) == 8000
    arps = [f for f in frames if f[12:14] == b"\x08\x06"]
    assert len(arps) == 2000 and len({f[6:12] for f in arps}) > 1900, "from made-up machines"
    w = Wire(hostile=True)
    frames, said = attack(w, "attack flood 5000", 6)
    nss = [f for f in frames if f[12:14] == b"\x86\xdd" and f[20] == 58 and f[54] == 135]
    assert said == "done flood" and len(nss) == 2000 and all(f[21] == 255 for f in nss)


def test_hostile_reset():
    w = Wire(hostile=True)
    c = Client(w, 7)
    c.connect()
    frames, said = attack(w, "attack reset 5000 %d" % c.sport)
    assert said == "done reset" and len(frames) == 5
    segs = [parse(f)["l4"] for f in frames]
    flags = [struct.unpack("!H", s[12:14])[0] & 0x3F for s in segs]
    seqs = [struct.unpack("!I", s[4:8])[0] for s in segs]
    acks = [struct.unpack("!I", s[8:12])[0] for s in segs]
    assert flags == [0x14, 0x14, 0x02, 0x18, 0x18]
    assert seqs[0] == (c.rcv + (1 << 30)) & 0xFFFFFFFF, "a reset outside the window"
    assert seqs[1] == c.rcv + 1, "a reset inside it, but not exactly next"
    assert seqs[3] == (c.rcv + (1 << 30)) & 0xFFFFFFFF and segs[3][20:] == b"forged data"
    assert acks[4] == c.seq + (1 << 20), "acknowledging bytes never sent"
    # The connection is still there afterwards (on testnet's side).
    assert w.router.conns
    assert attack(w, "attack reset 5000 1") == ([], "done reset")


def test_hostile_router_advertisements():
    w = Wire(hostile=True)
    frames, said = attack(w, "attack ra 5000", 6)
    assert said == "done ra" and len(frames) == 5
    hops = [f[21] for f in frames]
    srcs = [f[22:38] for f in frames]
    assert hops == [64, 255, 255, 255, 255]
    assert srcs[1][:2] == b"\xfd\x77" and all(s[:2] == b"\xfe\x80" for i, s in
                                                enumerate(srcs) if i != 1)
    assert not checksums_right(frames[2]) and checksums_right(frames[3])
    valid, preferred = struct.unpack("!II", frames[3][54 + 16 + 8 + 4:54 + 16 + 8 + 12])
    assert preferred > valid
    assert frames[4][54 + 16 + 8 + 2] == 96, "a 96-bit prefix"
    assert all(f[54 + 16 + 8 + 16:54 + 16 + 8 + 22] == bytes.fromhex("20010db80bad")
               for f in frames)


def test_hostile_dns():
    w = Wire(hostile=True)
    q = dns_query("slow.test.pbr", 1, ident=0x1234)
    w.put(udp4_frame(ME4, R4, 5353, 53, q))
    assert len(w.take()) == 1, "not armed yet: the true answer only"
    assert attack(w, "attack dns 5000") == ([], "done dns")
    w.put(udp4_frame(ME4, R4, 5353, 53, q))
    lies = [parse(f) for f in w.take()]
    assert len(lies) == 4
    for d in lies:
        a = dns_parse(d["l4"][8:])
        assert a["an"] and a["an"][0][-1] == b"\x06\x06\x06\x06"
    ids = [struct.unpack("!H", d["l4"][8:10])[0] for d in lies]
    sports = [struct.unpack("!H", d["l4"][:2])[0] for d in lies]
    assert ids[0] != 0x1234 and ids[1:] == [0x1234] * 3
    assert sports == [53, 5353, 53, 53]
    assert b"\x04slox" in lies[2]["l4"] and lies[3]["src"] == socket.inet_aton("192.168.77.2")
    w.tick(0.3)
    d = only(w.take())
    a = dns_parse(d["l4"][8:])
    assert struct.unpack("!H", d["l4"][8:10])[0] == 0x1234
    assert a["an"][0][-1] == R4


def test_retransmitted_syn_ack():
    w = Wire()
    c = Client(w, 80)
    c.put(0x02)
    first = c.segments()
    w.tick(1.1)
    again = c.segments()
    assert first[0][0] == again[0][0] and again[0][2] == 0x12, "SYN-ACK sent again"


def test_drops_are_counted_not_answered():
    w = Wire()
    w.put(b"\x01\x02")
    w.put(eth(ROUTER_MAC, 0x0800, b"\x45" + b"\0" * 10))
    w.put(eth(ROUTER_MAC, 0x8100, b"\0" * 50))
    w.put(b"\0" * 1600)
    assert not w.take()
    assert sum(w.router.drops.values()) == 4


def test_stream_link():
    """testnet.py as QEMU uses it: a program behind a Unix socket, each frame after its
    length. A ping goes in; its answer must come out, framed the same way."""
    work = tempfile.mkdtemp(prefix="testnet-")
    path = os.path.join(work, "net.sock")
    proc = subprocess.Popen([sys.executable, "-I", os.path.join(os.path.dirname(
        os.path.abspath(__file__)), "testnet.py"), "--stream", path, "--no-ipv6"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    try:
        for _ in range(100):
            if os.path.exists(path):
                break
            time.sleep(0.05)
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(path)
        s.settimeout(5)
        me = socket.inet_aton("192.168.77.50")
        echo = bytearray(b"\x08\x00\0\0\x00\x01\x00\x01" + b"through the socket")
        echo[2:4] = csum(echo).to_bytes(2, "big")
        frame = eth(ROUTER_MAC, 0x0800, ip4(me, R4, 1, bytes(echo)))
        # Sent in two pieces, to check the frame is put back together.
        s.sendall(struct.pack("!I", len(frame)) + frame[:10])
        time.sleep(0.05)
        s.sendall(frame[10:])
        buf = b""
        while len(buf) < 4 or len(buf) < 4 + struct.unpack("!I", buf[:4])[0]:
            buf += s.recv(4096)
        d = parse(buf[4:4 + struct.unpack("!I", buf[:4])[0]])
        assert d["dst"] == me and d["l4"][0] == 0 and d["l4"][8:] == b"through the socket"
        s.close()
        proc.terminate()
        proc.wait(timeout=5)
        assert not os.path.exists(path), "the socket file is removed when it stops"
    finally:
        proc.kill()
        proc.wait()
        shutil.rmtree(work, ignore_errors=True)


# ------------------------------------------------------------------------------------------
# Against Linux's own network stack and clients.

NS = "pbrtestnet"
HOST_IF, NS_IF = "pbrtn0", "pbrtn1"

DHCP_SCRIPT = """#!/bin/sh
[ "$1" = bound ] || exit 0
ip addr add "$ip/$mask" dev "$interface"
echo "lease $ip router $router dns $dns domain $domain" > "$PBR_LEASE_FILE"
"""


def linux_part():
    """Runs as root: a network namespace whose one port is joined to testnet."""
    here = os.path.dirname(os.path.abspath(__file__))

    def run(*cmd, check=True, ns=True, **kw):
        full = (["ip", "netns", "exec", NS] if ns else []) + list(cmd)
        r = subprocess.run(full, capture_output=True, text=True, timeout=60, **kw)
        if check and r.returncode:
            raise AssertionError("%s failed (%d): %s%s" % (" ".join(cmd), r.returncode,
                                                            r.stdout, r.stderr))
        return r.stdout

    def cleanup():
        subprocess.run(["ip", "netns", "del", NS], capture_output=True)
        subprocess.run(["ip", "link", "del", HOST_IF], capture_output=True)

    cleanup()
    work = tempfile.mkdtemp(prefix="testnet-")
    router = None
    try:
        run("ip", "netns", "add", NS, ns=False)
        run("ip", "link", "add", HOST_IF, "type", "veth", "peer", "name", NS_IF, ns=False)
        run("ip", "link", "set", NS_IF, "netns", NS, ns=False)
        # The host's end belongs to testnet alone: no addresses, no IPv6 of Linux's own.
        run("sysctl", "-qw", "net.ipv6.conf.%s.disable_ipv6=1" % HOST_IF, ns=False)
        run("ip", "link", "set", HOST_IF, "up", ns=False)
        run("ip", "link", "set", "lo", "up")
        # Linux leaves TCP's and UDP's checksums for a card to fill in, and a veth "card"
        # never does, so testnet would see them unfinished: Linux fills them in itself here.
        run("ethtool", "-K", NS_IF, "tx", "off")
        run("sysctl", "-qw", "net.ipv6.conf.%s.accept_ra=2" % NS_IF)
        run("ip", "link", "set", NS_IF, "up")
        log = open(os.path.join(work, "testnet.log"), "w")
        router = subprocess.Popen([sys.executable, "-I", os.path.join(here, "testnet.py"),
                                   "--raw", HOST_IF, "--ra-interval", "3",
                                   "--ntp-offset", "3600"],
                                  stdout=log, stderr=subprocess.STDOUT)
        time.sleep(0.5)

        script = os.path.join(work, "dhcp.sh")
        with open(script, "w") as f:
            f.write(DHCP_SCRIPT)
        os.chmod(script, 0o755)
        lease_file = os.path.join(work, "lease")
        env = dict(os.environ, PBR_LEASE_FILE=lease_file)
        run("busybox", "udhcpc", "-i", NS_IF, "-n", "-q", "-f", "-t", "5", "-T", "1",
            "-s", script, env=env)
        lease = open(lease_file).read().split()
        assert lease == ["lease", "192.168.77.100", "router", "192.168.77.1", "dns",
                         "192.168.77.1", "domain", "test.pbr"], lease
        print("  Linux: udhcpc got %s" % lease[1])

        run("ping", "-c", "2", "-W", "2", "192.168.77.1")
        print("  Linux: ping 192.168.77.1 answered")
        dig = ["dig", "@192.168.77.1", "+time=2", "+tries=2"]
        assert run(*dig, "+short", "www.test.pbr", "A").split() == ["192.168.77.1"]
        assert run(*dig, "+short", "www.test.pbr", "AAAA").split() == ["fd77::1"]
        assert run(*dig, "+short", "alias.test.pbr", "A").split() == \
            ["www.test.pbr.", "192.168.77.1"]
        assert "status: NXDOMAIN" in run(*dig, "nothing.test.pbr", "A")
        assert "status: REFUSED" in run(*dig, "example.com", "A")
        # Without EDNS the answer is too big for UDP: dig sees it truncated and asks over TCP.
        out = run(*dig, "+noedns", "many.test.pbr", "A")
        assert "Truncated, retrying in TCP mode" in out and out.count("\tA\t") == 40, out
        print("  Linux: dig's answers are right, over UDP and TCP")

        r = subprocess.run(["ip", "netns", "exec", NS, "curl", "-sS", "--max-time", "60",
                            "http://192.168.77.1/10mb"], capture_output=True, timeout=90)
        page = r.stdout
        assert r.returncode == 0, r.stderr
        assert hashlib.sha256(page).digest() == hashlib.sha256(
            testnet.big_page(10 << 20)).digest(), "the 10 MiB page arrived intact"
        print("  Linux: curl fetched the 10 MiB page intact")

        # SLAAC: the kernel makes an address from the advertised prefix.
        for _ in range(40):
            addrs = [line for line in run("ip", "-6", "addr", "show", "dev", NS_IF).splitlines()
                     if "fd77::" in line]
            if addrs and "tentative" not in addrs[0]:  # its duplicate check is over
                break
            time.sleep(0.25)
        else:
            raise AssertionError("no SLAAC address from the router advertisement")
        run("ping", "-6", "-c", "2", "-W", "2", "fd77::1")
        assert "Hello from the test network" in run("curl", "-sS", "--max-time", "20", "-g",
                                                    "http://[fd77::1]/hello.txt")
        print("  Linux: SLAAC, ping and HTTP over IPv6")

        # NTPsec's SNTP client, which only reports the clock's offset unless told to set it.
        # The router's clock is an hour ahead.
        said = json.loads(run("ntpdig", "-j", "-t", "5", "192.168.77.1"))
        assert said["stratum"] == 1 and abs(said["offset"] - 3600) < 5, said
        print("  Linux: ntpdig found the router's clock %+.1f s ahead" % said["offset"])
    except BaseException:
        if router:
            router.terminate()
            router.wait()
            print(open(os.path.join(work, "testnet.log")).read())
            router = None
        raise
    finally:
        if router:
            router.terminate()
            router.wait()
        cleanup()
        shutil.rmtree(work, ignore_errors=True)


def linux_check():
    needs = ["ip", "busybox", "dig", "curl", "ping", "ethtool", "ntpdig", "sudo"]
    missing = [n for n in needs if shutil.which(n) is None]
    if missing:
        print("testnet against Linux: skipped (no %s)" % ", ".join(missing))
        return
    if subprocess.run(["sudo", "-n", "true"], capture_output=True).returncode:
        print("testnet against Linux: skipped (needs root through sudo -n)")
        return
    print("testnet against Linux:")
    r = subprocess.run(["sudo", "-n", sys.executable, "-I", os.path.abspath(__file__),
                        "--linux"])
    if r.returncode:
        sys.exit("testnet against Linux: failed")


def main():
    if sys.argv[1:] == ["--linux"]:
        linux_part()
        return
    tests = [(n, f) for n, f in sorted(globals().items()) if n.startswith("test_")]
    for name, f in tests:
        f()
    print("testnet: %d tests passed" % len(tests))
    linux_check()


if __name__ == "__main__":
    main()

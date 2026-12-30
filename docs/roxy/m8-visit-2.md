# Roxy, M8 visit 2: the network stack on a real network (stage 7)

What it shows (docs/design/0043-m8-tests-stages-and-release.md, section 4): Roxy gets an
address from DHCP, IPv6 addresses from the router's advertisements, answers and asks over
both, looks names up, and sets its clock from NTP, all through the RTL8168E and the network
stack of note 0038. Roxy's whole network is **PItato** (Chris's Raspberry Pi 5) running
`tools/testnet.py` on its Ethernet port, joined to Roxy by the cable from visit 1. Nothing
reaches the home network or the internet (note 0043, Changes, 17 December).

**The stick** (30 December 2026, a release build of `948198b` with Intel's microcode, the PHY
patch, and `log=debug` in `cmdline.txt`): `build/release/roxy-m8-visit2b.zip` on Impala, holding
`roxy-m8-2b.img` (SHA-256 `539f3e4b…61e010e4`) and `roxy-m8-2b.sha256`. 710 MiB, so a 1 GB stick
or larger. **Don't use the first one** (`roxy-m8-visit2.zip`, 17 December): the desktop's Terminal had
no network then, so most of the commands below would have been refused.

**Tried first in QEMU** (Impala, the same image as a USB stick on the Roxy-like machine, with
`testnet.py --stream --ntp-offset 300` as its network), started through UEFI and then through the
BIOS, with the commands below typed into Terminal: the address 192.168.77.100, a link-local address
and two on `fd77::/64`; the pings, lookups and pages; `date` five minutes ahead. The second start kept
the link-local and the stable `fd77::` address (the secret saved in `System/network/secret`); only
the temporary one changed, as it should. The clock was stepped by a second or two more than the 300:
the battery clock is read in whole seconds, a moment before the kernel's own clock starts, so a
start is always a second or so behind until NTP puts it right.

## On PItato, before starting Roxy

The cable goes from PItato's Ethernet port straight to Roxy's. In a terminal on PItato, in a
copy of the repository (only `tools/testnet.py` is needed), so that Linux itself stays off the
port and `testnet.py` is the only thing on it:

```
sudo nmcli device set eth0 managed no
sudo ip addr flush dev eth0
sudo sysctl -w net.ipv6.conf.eth0.disable_ipv6=1
sudo ethtool -K eth0 gro off lro off
sudo ip link set eth0 up
sudo python3 -u tools/testnet.py --raw eth0 --ntp-offset 300 | tee testnet-a.txt
```

`--ntp-offset 300` makes its clock five minutes fast, so the step on Roxy is big enough to see
on screen. Its window lists every DHCP, NTP, DNS and web request as it comes. Leave it
running. Afterwards, `sudo nmcli device set eth0 managed yes` gives the port back to Linux.

## Steps

1. Write `roxy-m8-2b.img` with Rufus (Cancel if Windows offers to format).
2. **Start A, through UEFI** (boot menu, **F7**, the stick's UEFI entry). Let the desktop
   appear (the Welcome window first, as on a fresh stick), then open **Terminal** and type:
   - `net`: Card 0, the RTL8168E with its address and `link up at 1 Gbit/s`; an address
     `192.168.77.1xx/24`; three IPv6 addresses (`fe80::…` and two `fd77::…`); routes through
     192.168.77.1 and `fe80::50:42ff:fe52:1`; DNS servers 192.168.77.1 and `fd77::1`. A photo
     of this screen, please.
   - `ping 192.168.77.1` and `ping fd77::1`: four answers each, a millisecond or less.
   - `lookup www.test.pbr`: 192.168.77.1 and `fd77::1`. `lookup many.test.pbr`: 16 addresses
     (it has 40, too many for one UDP answer, so this one comes over TCP; the first 16 are shown).
   - `lookup nothing.test.pbr`: `lookup: no such name`.
   - `date`: **five minutes ahead** of a phone's clock. That is NTP's step; it comes up to a
     minute after the desktop, so try again if it isn't there yet.
   - `fetch http://www.test.pbr/hello.txt`: a short greeting.
   - `fetch http://www.test.pbr/10mb`: `200 OK`, its headers, and `10 MB of body`
     with how long it took and how fast: Roxy's real speed over the gigabit link. A photo of
     this one too.
   Then Start → Shut down.
3. **Start B, through the BIOS entry**: the same commands. In `net`, the `fe80::…` address and
   the first `fd77::…` address are the **same as in start A**; the second `fd77::…` (a
   temporary address, for privacy) is new. `date` again five minutes ahead.
4. **Pull the cable** for ten seconds in start B, put it back, wait for the light, and type
   `net` again: link up, the same addresses. Then shut down.
5. On PItato, stop `testnet.py` (**Ctrl+C**) and start it again **without** the offset:
   `sudo python3 -u tools/testnet.py --raw eth0 | tee testnet-b.txt`.
6. **Start C, through UEFI**: `date` now agrees with the phone (Roxy's battery clock was never
   changed: PrettyBigRock doesn't write the stepped time back to it). Shut down.
7. Bring the stick back to Impala, and `testnet-a.txt` and `testnet-b.txt` from PItato: I copy
   `System/logs/` off the stick (`tools/rockfs.py`) into `docs/roxy/m8-visit-2-logs/`.

If anything goes wrong on screen, a photo of it; the logs have the rest. If Roxy gets no
address at all, check that `testnet.py` printed `DHCP … DISCOVER` lines: if it printed none,
the frames aren't reaching PItato (the cable, or Linux still managing `eth0`).

## What I look for in the logs

- `net: RTL8168E (…) opened, link up at 1000 Mbit/s.` and then
  `net: RTL8168E has 192.168.77.1xx/24 (router 192.168.77.1) fe80::… fd77::… fd77::….` A card's
  addresses are logged once each time they change. On start A (a fresh stick) the IPv6 ones
  may change once early on, when the saved secret arrives; from start B on they shouldn't.
- `net: the clock was stepped by +300.… s.` in starts A and B, and in start C a step of about
  −300 s or, if the battery clock was close, a second or so. Whether it was **stepped** (three
  servers agreeing, note 0038, section 8) or only **slewed**.
- No `net: receive failed`, `packet area is broken`, `a limit was reached`, nor the driver
  restarting (`rtl8168: the card failed`).
- From PItato's side: one DHCP DISCOVER and REQUEST a start (the same address each time, as it
  hands one address to each machine), NTP from Roxy to .1, .2 and .3, and the DNS and HTTP
  requests from the commands.

Results go into DEVLOG, note 0038 (anything the real card taught us), and this sheet.

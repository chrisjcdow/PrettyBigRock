// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Read-only facts about the computer, for About and Terminal's `mem`, `disk`, `fetch` and `net`
/// (docs/design/0026-apps-m6-tests-and-stages.md, section 3; note 0038, section 5). Served by the users service; a
/// session's sandbox manager gives a copy, at start-up role 1005, to the system apps whose
/// manifest asks for `sysinfo`. Nothing in it says anything about other apps or other users.
/// Uptime isn't here: every program can read the monotonic clock.
interface pbr.sysinfo version 1;

/// One screen (as `pbr.display.sessions` describes it; copied until interfaces can import each
/// other, note 0008).
struct ScreenSummary { connector: string<32>, width: u32, height: u32, scale: u32 }

/// One volume the computer has, and how full it is.
struct VolumeInfo {
    label: string<64>,
    /// "RockFS", "FAT32", "empty" or "unknown".
    filesystem: string<16>,
    /// Bytes.
    size: u64,
    /// Free bytes, if its filesystem is being served (otherwise 0).
    free: u64,
    read_only: bool,
    in_memory: bool,
    /// The volume the system started from (with `System/users.txt`).
    system: bool,
}

/// The system's name and version: "PrettyBigRock", "2.0.0-alpha.1"; and whether it is a
/// development build, which trusts the public test keys (note 0042, decision 11).
@1 fn version() -> (name: string<64>, version: string<32>, development: bool) error SysinfoError;
/// The computer's memory and how much of it is free, in bytes.
@2 fn memory() -> (total: u64, available: u64) error SysinfoError;
/// The screens, if the display server is running.
@3 fn screens() -> (screens: list<ScreenSummary, 16>) error SysinfoError;
/// The volumes.
@4 fn volumes() -> (volumes: list<VolumeInfo, 32>) error SysinfoError;

/// The network: its cards, the machine's addresses and routes, and the DNS servers asked (note
/// 0038, section 5), from the network service's `pbr.network.control` (whose structs these copy).
/// `NotReady` if the network service isn't running.
@5 fn network() -> (cards: list<NetworkCard, 16>, addresses: list<NetworkAddress, 64>,
    routes: list<Route, 64>, dns: list<Address, 16>) error SysinfoError;

/// An IPv4 or IPv6 address. IPv4 addresses use the first 4 bytes; `scope` names the card for an
/// IPv6 link-local address.
struct Address { v6: bool, bytes: array<u8, 16>, scope: u32 }

/// A network card: what the driver calls it, its hardware address, whether it has a link, and
/// the link's speed in megabits a second (0 if the card doesn't say).
struct NetworkCard { model: string<64>, mac: array<u8, 6>, up: bool, megabits: u32 }

/// One of the machine's addresses, on the card at index `card` in `network`'s `cards`. The flags
/// are IPv6's: still being checked for duplicates, no longer used for new connections, and a
/// temporary address (RFC 8981).
struct NetworkAddress {
    card: u8,
    address: Address,
    prefix_len: u8,
    tentative: bool,
    deprecated: bool,
    temporary: bool,
}

/// Packets for `destination/prefix_len` leave through `card`, straight to their address
/// (`direct`) or to `router`.
struct Route { card: u8, destination: Address, prefix_len: u8, direct: bool, router: Address }

/// What can go wrong.
flexible enum SysinfoError {
    /// What it comes from isn't running yet (or any more): ask again later.
    NotReady @1,
}

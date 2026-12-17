// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Christopher Cameron-Dow

/// Making grants of the network (docs/design/0038-network-stack.md, section 5, and Changes, 17
/// December). Served by the network service, on its own endpoint under a badge only the
/// supervisor hands out: to the users service, which passes it to each session's sandbox
/// manager, and to the self-test. The operation numbers are far from `pbr.network`'s.
///
/// Only the service that receives on an endpoint can mint the *watched* badges (note 0013) that
/// let it hear when a grant has gone, so the sandbox manager asks here rather than badging a
/// capability itself. It keeps what it is given and hands the app a copy; revoking the kept one
/// takes the grant back, and with it every socket made under it.
interface pbr.network.control version 1;

/// What a grant allows, as in `pbr.network`.
enum Level {
    Local @1,
    Internet @2,
}

/// A new `pbr.network` capability for one app: `level`, and the TCP and UDP ports it may listen
/// on (no more than 16; port 0 isn't one). The capability can be copied and revoked by whoever
/// holds it.
@100 fn grant(level: Level, ports: list<u16, 16>) -> (network: handle<pbr.network>)
    error ControlError;

/// How many grants there are, and how many sockets are open under them (for tests and the
/// permissions viewer).
@101 fn counts() -> (grants: u32, sockets: u32) error ControlError;

flexible enum ControlError {
    /// An argument is out of range (port 0, or a port twice).
    BadArgument @1,
    /// A limit was reached: the service keeps at most 4096 grants.
    TooMany @2,
}

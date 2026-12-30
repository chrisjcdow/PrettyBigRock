# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
# The text shell (apps/shell; note 0018, section 6). It is trusted: it sees its session's whole
# tree, and holds the session's sandbox manager and users service. It asks for the terminal,
# and for system information, so that it answers `mem`, `uptime`, `disk` and `fetch` as
# Terminal does (they run the same shell, lib/shell). And for the network, which only these two
# built-in apps have in M8 (note 0038, section 5), for `net`, `ping`, `lookup` and `fetch URL`.
title "Shell"
budget 4M
trusted
terminal
sysinfo
network internet

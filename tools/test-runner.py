#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
"""Runs a test program with a memory limit and time limits, so that a runaway test fails
instead of taking the machine down with it.

On 29 November 2026 a `pbr-usb` test looped, allocating as it went, and grew to about 26 GB;
Impala ran out of memory and the session running it was killed (DEVLOG, that day). Since then
every host test runs through this.

Cargo starts every program it runs for the host through it (`.cargo/config.toml`'s `runner`):
test programs (which live in `target/*/deps/`) get the limits, anything else (`cargo xtask`,
`cargo run`) is started as it is. `cargo xtask test` also starts its Python tests through it,
with `--any` before the command so that the limits apply whatever it is.

The limits, each changeable through the environment:
- memory: `PBR_TEST_MEMORY_MB` (8192) megabytes of data (`RLIMIT_DATA`: what the program
  allocates), for the program and each process it starts; a test that asks for more fails with
  "memory allocation ... failed";
- each test: Rust's test harness says when a test "has been running for over 60 seconds";
  if that test still hasn't finished `PBR_TEST_GRACE_S` (60) seconds later, the program is
  stopped and the test named. (The harness itself can't stop one test on stable Rust.)
- the whole program: `PBR_TEST_TIMEOUT_S` (1200) seconds.
Setting `PBR_TEST_LIMITS=0` turns them off.
"""

import os
import re
import resource
import signal
import subprocess
import sys
import time

WARNING = re.compile(rb"test (\S+) has been running for over 60 seconds")
RESULT = re.compile(rb"test (\S+) \.\.\. ")


def number(name, default):
    try:
        return int(os.environ.get(name, default))
    except ValueError:
        sys.exit(f"test-runner: {name} must be a number")


def main():
    args = sys.argv[1:]
    forced = bool(args) and args[0] == "--any"
    if forced:
        args = args[1:]
    if not args:
        sys.exit("usage: test-runner.py [--any] PROGRAM [ARGUMENTS...]")
    is_test = forced or f"{os.sep}deps{os.sep}" in args[0]
    if not is_test or os.environ.get("PBR_TEST_LIMITS") == "0":
        os.execvp(args[0], args)

    memory = number("PBR_TEST_MEMORY_MB", 8192) << 20
    grace = number("PBR_TEST_GRACE_S", 60)
    whole = number("PBR_TEST_TIMEOUT_S", 1200)

    def limit():
        resource.setrlimit(resource.RLIMIT_DATA, (memory, memory))
        # Its own process group, so that whatever it starts is stopped with it.
        os.setpgrp()

    child = subprocess.Popen(args, stdout=subprocess.PIPE, preexec_fn=limit)
    out = child.stdout.fileno()
    os.set_blocking(out, False)
    started = time.monotonic()
    slow = {}  # test name -> when the harness said it was slow
    seen = b""
    why = None
    while True:
        try:
            chunk = os.read(out, 65536)
        except BlockingIOError:
            chunk = None
        if chunk == b"":
            break
        if chunk:
            sys.stdout.buffer.write(chunk)
            sys.stdout.buffer.flush()
            # Only whole lines are looked at; the rest waits for the next read. (A result line
            # ends in "ok" or "FAILED" on the same line as its name.)
            seen += chunk
            *lines, seen = seen.split(b"\n")
            now = time.monotonic()
            for line in lines:
                if m := WARNING.search(line):
                    slow.setdefault(m.group(1), now)
                elif m := RESULT.search(line):
                    slow.pop(m.group(1), None)
            seen = seen[-4096:]
        else:
            time.sleep(0.05)
        now = time.monotonic()
        late = [t for t, at in slow.items() if now - at > grace]
        if late:
            names = ", ".join(t.decode(errors="replace") for t in late)
            why = f"{names}: still running {60 + grace} seconds after it started"
        elif now - started > whole:
            why = f"the whole program ran for over {whole} seconds"
        if why:
            os.killpg(child.pid, signal.SIGKILL)
            break
    status = child.wait()
    if why:
        print(f"\ntest-runner: {args[0]} stopped: {why}.", file=sys.stderr)
        sys.exit(124)
    if status < 0:
        print(f"\ntest-runner: {args[0]} ended by signal {-status}.", file=sys.stderr)
        sys.exit(128 - status)
    sys.exit(status)


if __name__ == "__main__":
    main()

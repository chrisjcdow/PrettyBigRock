#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Turns the core dumps left by QEMU crashes into backtraces, for the Stress and CI workflows.
#
# Now and then QEMU itself crashes with SIGSEGV on GitHub's runners (STATUS, "Left open").
# A crash in the emulator is QEMU's bug, but PrettyBigRock may be what sets it off, so we want
# to see where QEMU was and what the guest was doing. The workflow points Linux's core dumps
# at one folder (`kernel.core_pattern`); this script asks gdb for every thread's backtrace in
# each core it finds there and writes them beside it, then compresses the core.
#
# Usage: qemu-backtraces.sh CORE_DIR
# Each core is named core.%E.%p: %E is the crashed program's path with '/' written as '!',
# so the program gdb needs comes from the name.
set -u
dir=${1:?usage: qemu-backtraces.sh CORE_DIR}
shopt -s nullglob
cores=()
for f in "$dir"/core.*; do
    # Leave out what an earlier pass wrote: backtraces and compressed cores.
    case $f in *.txt | *.zst) ;; *) cores+=("$f") ;; esac
done
if [ ${#cores[@]} -eq 0 ]; then
    echo "No QEMU core dumps."
    exit 0
fi
# Ubuntu's debuginfod server hands gdb the debug symbols of Ubuntu's own QEMU; a QEMU built
# from source by the workflow carries its own.
export DEBUGINFOD_URLS=https://debuginfod.ubuntu.com
for core in "${cores[@]}"; do
    name=${core##*/core.}
    exe=${name%.*}
    exe=${exe//!//}
    out=$core.backtrace.txt
    echo "Core $core from $exe: backtrace in $out"
    {
        echo "core: $core"
        echo "program: $exe"
        "$exe" --version | head -1
        gdb -batch -nx \
            -iex 'set debuginfod enabled on' \
            -ex 'info threads' \
            -ex 'thread apply all bt full' \
            "$exe" "$core" 2>&1
    } >"$out"
    # The first lines of the crashed thread's backtrace, straight into the job's log.
    grep -m1 -A25 '^Thread 1 ' "$out" || head -40 "$out"
    zstd -q --rm -9 "$core"
done

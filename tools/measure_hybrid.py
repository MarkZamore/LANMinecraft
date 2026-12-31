#!/usr/bin/env python3
"""Compare two debug LAN transports on the same Windows machine (Python 3.11+).

python -B tools/measure_hybrid.py path/to/568/debug/LANMinecraft.exe path/to/569/debug/LANMinecraft.exe

Four real TCP/TLS sessions, simulated Steam invitation and game payloads.
Measure only the eight Rust children, separately for four hosts and guests.
CPU percent is a fraction of one logical core. Private bytes count committed
memory, while the summed working sets can include pages shared by processes.
Use executable paths in a registered artifacts/agent-runs/<task> stand.
--diagnostics requests active samples in both builds, verifies that only the
newer build supplies them, and checks automatic disposal on disconnect.
"""

import argparse
import asyncio
from contextlib import AsyncExitStack, contextmanager
import ctypes as ct
from ctypes import wintypes as wt
from hashlib import file_digest
import json
import os
from pathlib import Path
from random import Random
import stat
from statistics import median
from time import perf_counter, time
from uuid import uuid4

from test_hybrid_transport import MIB, connect, duplex, offer_from, require, worker

PAIRS = 4
TPS = 20


class Memory(ct.Structure):
    # PROCESS_MEMORY_COUNTERS_EX uses native SIZE_T even for 32-bit Python.
    _fields_ = [
        ("cb", wt.DWORD), ("faults", wt.DWORD),
        ("peak_ws", ct.c_size_t), ("working_set", ct.c_size_t),
        ("quotas", ct.c_size_t * 4), ("pagefile", ct.c_size_t),
        ("peak_pagefile", ct.c_size_t), ("private", ct.c_size_t),
    ]


def function(library, name, result, *args):
    call = getattr(library, name)
    call.restype = result
    call.argtypes = args
    return call


kernel = ct.WinDLL("kernel32", use_last_error=True)
create_event = function(kernel, "CreateEventW", wt.HANDLE, wt.LPVOID, wt.BOOL, wt.BOOL, wt.LPCWSTR)
open_process = function(kernel, "OpenProcess", wt.HANDLE, wt.DWORD, wt.BOOL, wt.DWORD)
close_handle = function(kernel, "CloseHandle", wt.BOOL, wt.HANDLE)
get_times = function(kernel, "GetProcessTimes", wt.BOOL, wt.HANDLE,
                     *([ct.POINTER(ct.c_ulonglong)] * 4))
get_cycles = function(kernel, "QueryProcessCycleTime", wt.BOOL,
                      wt.HANDLE, ct.POINTER(ct.c_ulonglong))
get_memory = function(kernel, "K32GetProcessMemoryInfo", wt.BOOL,
                      wt.HANDLE, ct.POINTER(Memory), wt.DWORD)
open_file = function(kernel, "CreateFileW", wt.HANDLE, wt.LPCWSTR, wt.DWORD,
                     wt.DWORD, wt.LPVOID, wt.DWORD, wt.DWORD, wt.HANDLE)
read_file = function(kernel, "ReadFile", wt.BOOL, wt.HANDLE, wt.LPVOID,
                     wt.DWORD, ct.POINTER(wt.DWORD), wt.LPVOID)


@contextmanager
def session_dir(exe):
    folder = exe.parent
    created = []
    try:
        for part in ("Minecraft", "Launcher", "NoticeOverlay", "Sessions", uuid4().hex):
            folder /= part
            try:
                folder.mkdir()
                created.append(folder)
            except FileExistsError:
                if len(part) == 32 or not folder.is_dir() or (
                    folder.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
                ):
                    raise RuntimeError("Invalid benchmark session path") from None
        try:
            yield folder
        finally:
            (folder / "network.request").unlink(missing_ok=True)
    finally:
        for owned in reversed(created):
            owned.rmdir()


async def spawn(stack, exe, role, directory, peer):
    # All children are spawned sequentially. Scope the environment override
    # just to startup so that the normal integration test remains unchanged.
    env = {"LM_NETWORK_DIR": str(directory), "LM_NETWORK_ID": str(peer)}
    previous = {k: os.environ.get(k) for k in env}
    os.environ.update(env)
    try:
        return await stack.enter_async_context(worker(exe, role))
    finally:
        for key, value in previous.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def request_samples(dirs):
    expiry = str(int(time() * 1000) + 25_000)
    for directory in dirs:
        (directory / "network.request").write_text(expiry, encoding="ascii")


def valid_sample(path):
    # The Rust writer uses FILE_FLAG_DELETE_ON_CLOSE. Python's default CRT
    # open does not grant FILE_SHARE_DELETE, unlike the production consumer.
    handle = open_file(str(path), 0x80000000, 7, None, 3, 0x00200000, None)
    if handle == wt.HANDLE(-1).value:
        return False
    data = ct.create_string_buffer(256)
    size = wt.DWORD()
    try:
        if not read_file(handle, data, len(data), ct.byref(size), None):
            return False
    finally:
        close_handle(handle)
    try:
        ts, local, remote, delay, pending, reconnects, *extra = data.raw[:size.value].split(b"\t")
        return (local == remote == b"127.0.0.1" and 0 <= time() * 1000 - int(ts) < 5000
                and int(delay) >= -1 and int(pending) >= 0 and int(reconnects) == 0
                and (not extra or len(extra) == 1 and int(extra[0]) >= -1))
    except ValueError:
        return False


@contextmanager
def process_handle(pid):
    handle = open_process(0x0400 | 0x0010, False, pid)  # QUERY_INFORMATION | VM_READ
    if not handle:
        raise ct.WinError(ct.get_last_error())
    try:
        yield handle
    finally:
        close_handle(handle)


def snapshot(handles):
    cpu = working = private = cycles = 0
    times = [ct.c_ulonglong() for _ in range(4)]
    mem = Memory(cb=ct.sizeof(Memory))
    counter = ct.c_ulonglong()
    for handle in handles:
        if not get_times(handle, *(ct.byref(t) for t in times)):
            raise ct.WinError(ct.get_last_error())
        if not get_memory(handle, ct.byref(mem), mem.cb):
            raise ct.WinError(ct.get_last_error())
        if not get_cycles(handle, ct.byref(counter)):
            raise ct.WinError(ct.get_last_error())
        cycles += counter.value
        cpu += times[2].value + times[3].value  # kernel + user, units of 100 ns
        working += mem.working_set
        private += mem.private
    return cpu / 10_000_000, working / MIB, private / MIB, cycles


def metrics(samples, elapsed):
    cpu = samples[-1][0] - samples[0][0]
    return {
        "cpu_ms": round(cpu * 1000, 3),
        "cpu_pct_one_core": round(cpu * 100 / elapsed, 3),
        # GetProcessTimes can report zero for very short bursts. Keep cycles
        # as an independent counter, never convert them into elapsed time.
        "megacycles": round((samples[-1][3] - samples[0][3]) / 1e6, 3),
        "median_working_set_MiB": round(median(v[1] for v in samples), 3),
        "median_private_MiB": round(median(v[2] for v in samples), 3),
        "max_sampled_private_MiB": round(max(v[2] for v in samples), 3),
    }


def payloads():
    # Each pair gets a distinct deterministic trace. Short bidirectional updates
    # every 50 ms and a larger world-data burst once per second, staggered.
    rng = Random(568)
    return [[(rng.randbytes(131072 if tick == i * 5 else 4096), rng.randbytes(256))
             for i in range(PAIRS)] for tick in range(TPS)]


async def phase(pairs, handles, seconds, trace=None, requests=()):
    samples = {group: [] for group in handles}

    def sample():
        for group, group_handles in handles.items():
            samples[group].append(snapshot(group_handles))

    latencies = []
    byte_count = 0
    start = perf_counter()
    sample()
    for tick in range(seconds * TPS):
        if requests and tick % (10 * TPS) == 0:
            request_samples(requests)
        if trace:
            packets = trace[tick % TPS]
            sent = perf_counter()
            async with asyncio.TaskGroup() as tasks:
                for (host, guest), (tx, rx) in zip(pairs, packets, strict=True):
                    tasks.create_task(duplex(host, guest, tx, rx))
                    byte_count += len(tx) + len(rx)
            latencies.append(1000 * (perf_counter() - sent))
        await asyncio.sleep(max(0, start + (tick + 1) / TPS - perf_counter()))
        if (tick + 1) % 5 == 0:
            sample()
    elapsed = perf_counter() - start
    report = {k: metrics(v, elapsed) for k, v in samples.items()}
    report["seconds"] = round(elapsed, 3)
    if trace:
        report.update({
            "verified_bytes": byte_count,
            "tick_p95_ms": round(sorted(latencies)[int(.95 * len(latencies)) - 1], 3),
            "ticks_over_50ms": sum(t > 50 for t in latencies),
        })
    return report


async def measure(exe, seconds, trace, diagnostics, expect_samples):
    async with AsyncExitStack() as stack:
        pairs = []
        handles = {"hosts": [], "guests": []}
        # A host shares one game's notice directory between four peers.
        dirs = [stack.enter_context(session_dir(exe)) for _ in range(PAIRS + 1)]
        requests = dirs if diagnostics else ()
        if requests:
            hint = create_event(None, True, False, r"Local\LANMinecraft.NetworkDiagnostics.569")
            if not hint:
                raise ct.WinError(ct.get_last_error())
            stack.callback(close_handle, hint)
            request_samples(requests)
        outputs = []
        host_id = 76561197960265729
        for number in range(1, PAIRS + 1):
            peer = host_id + number
            host = await spawn(stack, exe, "host", dirs[0], peer)
            guest = await spawn(stack, exe, "guest", dirs[number], host_id)
            outputs.extend((dirs[0] / f"direct-{peer}.tsv", dirs[number] / f"direct-{host_id}.tsv"))
            await connect(host, guest, await offer_from(host))
            pairs.append((host, guest))
            for group, child in (("hosts", host), ("guests", guest)):
                handles[group].append(stack.enter_context(process_handle(child.pid)))
        await asyncio.sleep(1)
        idle = await phase(pairs, handles, seconds, requests=requests)
        await phase(pairs, handles, 1, trace, requests)  # warm up before collecting load samples
        load = await phase(pairs, handles, seconds, trace, requests)
        if expect_samples:
            async with asyncio.timeout(3):
                while not all(valid_sample(path) for path in outputs):
                    await asyncio.sleep(0.05)
        else:
            require(not any(path.exists() for path in outputs), "Unexpected sample files")
        # Let one side initiate a clean disconnect. Two simultaneous closes
        # race the last heartbeat on the 568 baseline.
        for host, _ in pairs:
            host.stdin.close()
        async with asyncio.timeout(12):
            for host, guest in pairs:
                for child in (host, guest):
                    require(not await child.stdout.read(1), "Unexpected trailing data")
                    require(await child.wait() == 0, "Unexpected exit at disconnect")
        require(not any(path.exists() for path in outputs), "Leaked samples after shutdown")
        return {"idle": idle, "load": load, "verified_samples": len(outputs) if expect_samples else 0}


async def main(args):
    builds = {}
    stands = Path(__file__).resolve().parents[1] / "artifacts" / "agent-runs"
    for key in ("before", "after"):
        exe = getattr(args, key).resolve(strict=True)
        if exe.parent.name.lower() != "debug" or not exe.is_file():
            raise SystemExit("Use two development builds from Cargo debug directories")
        if not exe.is_relative_to(stands) or not (stands / exe.relative_to(stands).parts[0] / "RUN.json").is_file():
            raise SystemExit("Use a registered benchmark stand only")
        with exe.open("rb") as file:
            digest = file_digest(file, "sha256").hexdigest()
        builds[key] = (exe, digest)
    print(json.dumps({"sha256": {k: v[1] for k, v in builds.items()},
                      "logical_processors": os.cpu_count(), "pairs": PAIRS, "tps": TPS,
                      "seconds_per_phase": args.seconds, "rounds": args.rounds,
                      "diagnostics": args.diagnostics}), flush=True)
    trace = payloads()
    results = {key: [] for key in builds}
    for index in range(args.rounds):
        for key in (reversed(builds) if index % 2 else builds):
            exe, digest = builds[key]
            with exe.open("rb") as file:
                if file_digest(file, "sha256").hexdigest() != digest:
                    raise SystemExit("Benchmark input changed during comparison")
            async with asyncio.timeout(args.seconds * 2 + 60):
                run = await measure(exe, args.seconds, trace, args.diagnostics,
                                    args.diagnostics and key == "after")
            results[key].append(run)
            print(json.dumps({"round": index + 1, "build": key, **run}), flush=True)
    print(json.dumps({"medians": {k: summarize(v) for k, v in results.items()}}))


def summarize(values):
    if isinstance(values[0], dict):
        return {k: summarize([v[k] for v in values]) for k in values[0]}
    return round(median(values), 3)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--diagnostics", action="store_true")
    parser.add_argument("--rounds", type=int, default=4, choices=range(1, 11))
    parser.add_argument("--seconds", type=int, default=10, choices=range(1, 61))
    options = parser.parse_args()
    try:
        asyncio.run(main(options))
    except Exception as exc:
        # Never include a pipe payload or a private invitation in a report.
        while isinstance(exc, BaseExceptionGroup):
            exc = exc.exceptions[0]
        detail = str(exc) if type(exc) is RuntimeError else type(exc).__name__
        raise SystemExit(f"Measurement failed ({detail})") from None

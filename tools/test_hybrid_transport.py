#!/usr/bin/env python3
"""Local LAN pipe QA using a development launcher, no accounts or game instances.

python -B tools/test_hybrid_transport.py <path-to-debug-LANMinecraft.exe>

Runs the real host/guest processes and their TCP/TLS connection. Steam's private
offer handoff is simulated in memory. Never print offers, keys or child output.
"""

import argparse
import asyncio
from contextlib import asynccontextmanager
from pathlib import Path
from random import Random
from statistics import median
from time import perf_counter


IP = "127.0.0.1"
MIB = 1024 * 1024


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


@asynccontextmanager
async def worker(exe, role):
    child = await asyncio.create_subprocess_exec(
        str(exe), "--lan-" + role, stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
    )
    try:
        yield child
    finally:
        if child.returncode is None:
            try:
                child.kill()
            except ProcessLookupError:
                pass
        child.stdin.close()
        # A full stdout buffer otherwise prevents wait() from completing.
        await child.stdout.read()
        await child.wait()


async def send(child, payload):
    child.stdin.write(payload)
    await child.stdin.drain()


async def offer_from(host, ip=IP):
    await send(host, (ip + "\n").encode())
    offer = (await host.stdout.readline()).rstrip(b"\r\n")
    fields = offer.split(b",")
    require(len(fields) == 4 and fields[0] == b"v1" and len(fields[3]) == 43,
            "Unexpected host offer")
    # The interruption test must never act as a proxy to non-loopback hosts.
    address, _, port = fields[1].rpartition(b":")
    expected = b"[::1]" if ip == "::1" else IP.encode()
    require(address == expected and port.isdigit() and 0 < int(port) <= 65535,
            "Expected a local host endpoint")
    return fields


async def connect(host, guest, fields, ip=IP):
    await send(guest, ip.encode() + b" " + b",".join(fields) + b"\n")
    for child in host, guest:
        require((await child.stdout.readline()).rstrip(b"\r\n") == b"OK",
                "Host and guest must both confirm admission")


async def transfer(sender, receiver, data):
    async def read():
        require(await receiver.stdout.readexactly(len(data)) == data,
                "Binary stream differs or crossed sessions")

    async with asyncio.TaskGroup() as tasks:
        tasks.create_task(send(sender, data))
        tasks.create_task(read())


async def duplex(host, guest, forward, backward):
    async with asyncio.TaskGroup() as tasks:
        tasks.create_task(transfer(host, guest, forward))
        tasks.create_task(transfer(guest, host, backward))


async def finish(host, guest):
    for child in host, guest:
        child.stdin.close()
    async with asyncio.timeout(8):
        for child in host, guest:
            require(not await child.stdout.read(1), "Data duplicated after payload")
            require(await child.wait() == 0, "Unexpected exit after stdin EOF")


async def rejected_token(exe):
    async with worker(exe, "host") as host:
        offer = await offer_from(host)
        token = offer[-1]
        wrong = (b"A" if token[:1] != b"A" else b"B") + token[1:]
        async with proxy(offer) as (relay, routed), worker(exe, "guest") as intruder:
            await send(intruder, IP.encode() + b" " + b",".join(routed[:-1] + [wrong]) + b"\n")
            # A broken guest executable or an offline host is not a passing negative test.
            async with asyncio.timeout(5):
                await relay.responded.wait()
            try:
                async with asyncio.timeout(2):
                    require(not await intruder.stdout.read(1), "Invalid token received data")
            except TimeoutError:
                # Some guests retry while the host is still accepting peers.
                # Stop this process before the valid invitation expires.
                pass
        # A failed attempt must neither consume the invitation nor feed any
        # bytes to the host. A stray OK is caught by the exact comparison.
        async with worker(exe, "guest") as guest:
            await connect(host, guest, offer)
            await duplex(host, guest, b"accepted-host", b"accepted-guest")
            await finish(host, guest)
    print("PASS wrong token rejected, valid offer still usable", flush=True)


async def ipv6(exe):
    async with worker(exe, "host") as host, worker(exe, "guest") as guest:
        await connect(host, guest, await offer_from(host, "::1"), "::1")
        await duplex(host, guest, bytes(range(256)), bytes(reversed(range(256))))
        await finish(host, guest)
    print("PASS IPv6 duplex", flush=True)


async def concurrent(exe):
    barrier = asyncio.Barrier(4)
    ready, elapsed, probes = [], [], []
    size = 4 * MIB

    async def pair(number):
        stream = Random(number)
        forward = stream.randbytes(size)
        backward = stream.randbytes(size)
        started = perf_counter()
        async with worker(exe, "host") as host, worker(exe, "guest") as guest:
            await connect(host, guest, await offer_from(host))
            ready.append(perf_counter() - started)
            await barrier.wait()
            for n in (1, 9, 255, 1024, 8193):
                probe = stream.randbytes(n)
                start = perf_counter()
                await transfer(host, guest, probe)
                await transfer(guest, host, probe)
                probes.append(perf_counter() - start)
            await barrier.wait()
            start = perf_counter()
            await duplex(host, guest, forward, backward)
            elapsed.append(perf_counter() - start)
            await finish(host, guest)

    async with asyncio.TaskGroup() as tasks:
        for i in range(4):
            tasks.create_task(pair(i))
    print(f"PASS 4 simultaneous duplex pairs, {8 * size // MIB} MiB verified, "
          f"median start+handshake {median(ready)*1000:.1f} ms, "
          f"median pipe roundtrip {median(probes)*1000:.2f} ms, "
          f"longest transfer {max(elapsed):.3f} s", flush=True)


class Relay:
    """Forward opaque TCP streams locally. Break just one connection mid-send."""

    def __init__(self, port):
        self.port = port
        self.sessions = 0
        self.armed = False
        self.responded = asyncio.Event()
        self.dropped = asyncio.Event()
        self.active = set()

    async def pipe(self, reader, writer, to_host):
        while data := await reader.read(16384):
            if to_host and self.armed:
                self.armed = False
                self.dropped.set()
                return
            writer.write(data)
            await writer.drain()
            if not to_host:
                self.responded.set()

    async def forward(self, downstream, client):
        self.active.add(asyncio.current_task())
        upstream = None
        tasks = []
        try:
            incoming, upstream = await asyncio.open_connection(IP, self.port)
            self.sessions += 1
            tasks = [
                asyncio.create_task(self.pipe(downstream, upstream, True)),
                asyncio.create_task(self.pipe(incoming, client, False)),
            ]
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        except ConnectionError:
            pass
        finally:
            for writer in (upstream, client):
                if writer:
                    writer.transport.abort()
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            self.active.discard(asyncio.current_task())


@asynccontextmanager
async def proxy(offer):
    relay = Relay(int(offer[1].rpartition(b":")[2]))
    server = await asyncio.start_server(relay.forward, IP, 0)
    try:
        async with server:
            routed = offer.copy()
            routed[1] = f"{IP}:{server.sockets[0].getsockname()[1]}".encode()
            yield relay, routed
    finally:
        remaining = tuple(relay.active)
        for task in remaining:
            task.cancel()
        await asyncio.gather(*remaining, return_exceptions=True)


async def interruption(exe):
    async with worker(exe, "host") as host, worker(exe, "guest") as guest:
        async with proxy(await offer_from(host)) as (relay, offer):
            await connect(host, guest, offer)
            await duplex(host, guest, b"first", b"second")
            stream = Random(568)
            forward, backward = stream.randbytes(MIB), stream.randbytes(MIB)
            relay.armed = True
            start = perf_counter()
            async with asyncio.timeout(12):
                await duplex(host, guest, forward, backward)
            duration = perf_counter() - start
            require(relay.dropped.is_set() and relay.sessions >= 2,
                    "Connection never broke and resumed")
            await finish(host, guest)
    print(f"PASS TCP interruption and recovery, 2 MiB verified in {duration:.3f} s")


async def main(exe):
    for scenario in (rejected_token, ipv6, concurrent, interruption):
        print(f"Running {scenario.__name__}", flush=True)
        async with asyncio.timeout(45):
            await scenario(exe)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    args = parser.parse_args()
    path = args.exe.resolve(strict=True)
    if not path.is_file() or path.parent.name.lower() != "debug":
        parser.error("Supply a development build from Cargo's debug directory")
    try:
        asyncio.run(main(path))
    except Exception as error:
        while isinstance(error, BaseExceptionGroup):
            error = error.exceptions[0]
        # In particular, do not echo the contents of a malformed offer.
        detail = str(error) if type(error) is RuntimeError else type(error).__name__
        raise SystemExit(f"FAILED {detail}") from None

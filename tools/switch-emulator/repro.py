"""Reproduce the alpha.2 heap corruption by running a real AriaNX release on a PC.

    python repro.py AriaNX.nro
    python repro.py AriaNX.nro --csv runs.csv
    python repro.py AriaNX.nro --trace 1

The decoder, FFmpeg and the allocator are the release's own code. This script stands in
for the app: it opens and closes decoders and holds pictures the way the player and the
renderer do. Each run uses a different heap layout and the same one every time.
"""

from __future__ import annotations

import argparse
import csv
import os
import random
import struct
import sys
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from dataclasses import astuple, dataclass, fields
from itertools import repeat
from pathlib import Path

from machine import Crash, Machine, Stuck

ARGUMENTS = 0x30000000
HEVC = 0x100
INTERRUPTIONS = 6
# Offsets in FFmpeg 7.1: AVFrame.buf[0], AVFrame.hw_frames_ctx, AVBufferRef.data, AVBuffer.refcount
FRAME_BUFFER, FRAME_POOL, DATA, COUNT = 200, 352, 8, 16


@dataclass(frozen=True)
class Policy:
    """What the app does. The defaults are alpha.3 and later."""

    replace: bool = False  # open a new decoder after an interruption, instead of flushing
    clone: bool = False  # hold a cloned AVFrame in each GPU slot, instead of its buffer
    reconnect: bool = False  # end the session at every interruption
    late: bool = False  # and close the old renderer after the next decoder opens


CASES = {
    "alpha.2": Policy(replace=True, clone=True),
    "alpha.2 with alpha.3 surface references": Policy(replace=True),
    "alpha.2 with alpha.3 decoder reuse": Policy(clone=True),
    "alpha.3": Policy(),
    "alpha.3, reconnecting every time": Policy(reconnect=True),
    "alpha.3, old renderer closing late": Policy(reconnect=True, late=True),
}


@dataclass
class Run:
    build: str
    case: str
    seed: int
    decoders: int = 0
    freed_driver_uses: int = 0
    wild_updates: int = 0
    outcome: str = "clean"
    last_wild_write: str = ""
    during: str = ""
    stopped_at: str = ""
    callers: str = ""


def pictures() -> list[bytes]:
    """Split the clip into one packet per picture."""
    data = Path(__file__).with_name("clip.hevc").read_bytes()
    packets, start, at = [], 0, data.find(b"\0\0\1")
    while at >= 0:
        following = data.find(b"\0\0\1", at + 3)
        if data[at + 3] >> 1 & 63 < 32:  # a slice, and the clip has one per picture
            end = following - (data[following - 1] == 0) if following >= 0 else len(data)
            packets.append(data[start:end])
            start = end
        at = following
    return packets


class Refused(Exception):
    """The decoder returned an error."""


class Client:
    def __init__(self, machine: Machine, policy: Policy, seed: int, run: Run, log=None):
        self.m, self.policy, self.run, self.log = machine, policy, run, log
        self.random = random.Random(seed)
        self.pictures = pictures()
        self.decoder = self.pool = self.retained = self.slot = 0
        self.slots, self.imports, self.packets, self.objects = [0, 0], {}, [], []
        self.step, self.driver_freed = "start", False
        machine.uc.mem_map(ARGUMENTS, 0x1000)
        machine.uc.mem_write(ARGUMENTS + 0x100, b"nvtegra\0")
        options = struct.pack("<8i", 1280, 720, 60, 1, 0, 1, 0, 0)
        machine.uc.mem_write(ARGUMENTS + 0x200, options)
        machine.watch("av_buffer_ref", lambda: self.check_count(machine.x(0), "+1"))
        machine.watch("av_buffer_unref", lambda: self.check_count(machine.get(machine.x(0)), "-1"))
        machine.watch("_free_r", self.check_free)
        machine.watch("av_nvtegra_driver_init", self.check_driver)

    # Observe the library without changing it.

    def driver(self) -> int:
        return self.m.get(self.m.at("g_driver_state_ref"))

    def check_free(self) -> None:
        if not self.driver_freed and self.driver() and self.m.x(1) == self.driver():
            self.driver_freed = True
            self.say("the library frees the driver reference it still points to")

    def check_driver(self) -> None:
        if not self.driver():
            self.driver_freed = False
        elif self.driver_freed:
            self.run.freed_driver_uses += 1
            self.say("the library copies the freed driver reference")

    def check_count(self, reference: int, change: str) -> None:
        """A reference count may only change inside a block that is in use."""
        if not reference:
            return
        counter = self.m.get(reference) + COUNT
        owner = self.m.owner(counter)
        if owner != "used":
            self.run.wild_updates += 1
            self.run.last_wild_write = change
            caller = self.m.name(self.m.x(30))
            self.say(f"{caller} applies {change} at {counter:#x}, owned by {owner}")

    def say(self, message: str) -> None:
        if self.log:
            self.log(f"{self.step}: {message}")

    # References, as the app holds them.

    def check(self, error: int) -> None:
        if error & 0xFFFFFFFF:
            raise Refused(f"error {(error & 0xFFFFFFFF) - (1 << 32)}")

    def release(self, function: str, pointer: int) -> None:
        if pointer:
            self.m.put(ARGUMENTS + 0x20, pointer)
            self.m.call(function, ARGUMENTS + 0x20)

    def open_decoder(self) -> None:
        self.run.decoders += 1
        self.step = f"open decoder {self.run.decoders}"
        self.say("begin")
        at = ARGUMENTS
        codec = self.m.call("art_codec", HEVC, at)
        error = self.m.call("art_decoder_open", at + 0x10, codec, at + 0x200, at + 0x100, 0)
        self.check(error)
        self.decoder = self.m.get(at + 0x10)

    def close_decoder(self) -> None:
        self.step = f"close decoder {self.run.decoders}"
        self.m.call("art_decoder_free", self.decoder)
        self.decoder = 0

    def decode(self, packet: bytes) -> list[int]:
        self.step = f"decode with decoder {self.run.decoders}"
        data = self.m.call("malloc", len(packet))
        self.m.uc.mem_write(data, packet)
        error = self.m.call("art_send", self.decoder, data, len(packet), self.m.jobs)
        self.check(error)
        frames = []
        while self.m.call("art_receive", self.decoder, ARGUMENTS + 0x18) & 0xFFFFFFFF == 1:
            frames.append(self.m.get(ARGUMENTS + 0x18))
        self.m.call("free", data)
        return frames

    def present(self, frame: int) -> None:
        """Follow ar_video_present_nvtegra, without the GPU."""
        self.step = f"show a picture from decoder {self.run.decoders}"
        get = self.m.get
        pool = get(frame + FRAME_POOL)
        if not self.pool or get(self.pool + DATA) != get(pool + DATA):
            self.retire(0)
            self.retire(1)
            self.clear_imports()
            self.pool = self.m.call("av_buffer_ref", pool)
        self.slot ^= 1
        self.retire(self.slot)
        surface = get(frame + FRAME_BUFFER)
        mapping = get(get(surface + DATA))
        if get(mapping + DATA) not in self.imports:
            self.imports[get(mapping + DATA)] = self.m.call("av_buffer_ref", mapping)
        hold = ("av_frame_clone", frame) if self.policy.clone else ("av_buffer_ref", surface)
        self.slots[self.slot] = self.m.call(*hold)
        self.retained, previous = frame, self.retained
        self.release("av_frame_free", previous)

    def retire(self, slot: int) -> None:
        held, self.slots[slot] = self.slots[slot], 0
        self.release("av_frame_free" if self.policy.clone else "av_buffer_unref", held)

    def clear_imports(self) -> None:
        for mapping in self.imports.values():
            self.release("av_buffer_unref", mapping)
        self.imports = {}
        self.pool, previous = 0, self.pool
        self.release("av_buffer_unref", previous)

    def close_renderer(self) -> None:
        self.step = "close the renderer"
        self.retire(0)
        self.retire(1)
        self.clear_imports()
        self.retained, previous = 0, self.retained
        self.release("av_frame_free", previous)

    # The rest of the app, as far as the allocator can tell.

    def fill_heap(self) -> None:
        sizes = (0x300, 0x1800, 0x5000, 0x9000, 0x20000, 0x3A000, 0x48000, 0x90000)
        blocks = [self.m.call("malloc", self.random.choice(sizes)) for _ in range(60)]
        for block in blocks[1::2]:
            self.m.call("free", block)

    def churn(self) -> None:
        self.step = "other threads"
        for blocks, sizes, count, keep in (
            (self.packets, (1440, 1488, 1504, 5600), 12, 40),
            (self.objects, (24, 40, 64, 104, 176, 256, 400), 16, 160),
        ):
            blocks += [self.m.call("malloc", self.random.choice(sizes)) for _ in range(count)]
            self.random.shuffle(blocks)
            while len(blocks) > keep:
                self.m.call("free", blocks.pop())

    # What the player does.

    def show(self) -> None:
        for packet in self.pictures[: self.random.randint(2, len(self.pictures))]:
            self.churn()
            for frame in self.decode(packet):
                self.present(frame)

    def interrupt(self) -> None:
        if self.policy.late:
            self.close_decoder()
            self.open_decoder()
            self.close_renderer()
        elif self.policy.reconnect:
            self.end_session()
            self.open_decoder()
        elif self.policy.replace:
            self.close_decoder()
            self.open_decoder()
        else:
            self.step = f"flush decoder {self.run.decoders}"
            self.m.call("avcodec_flush_buffers", self.m.get(self.decoder))

    def end_session(self) -> None:
        # Stopping the stream can close the decoder before or after the renderer.
        steps = [self.close_decoder, self.close_renderer]
        self.random.shuffle(steps)
        for step in steps:
            step()

    def play(self) -> None:
        self.fill_heap()
        self.open_decoder()
        self.show()
        for _ in range(INTERRUPTIONS):
            self.interrupt()
            self.show()
        self.end_session()
        self.step = "exit"
        if self.driver():
            self.run.outcome = "driver still open"


def simulate(nro: str, case: str, seed: int, log=None) -> Run:
    machine = Machine(nro)
    run = Run(machine.build[:16], case, seed)
    client = Client(machine, CASES[case], seed, run, log)
    try:
        client.play()
    except Crash as crash:
        run.outcome = "stuck" if isinstance(crash, Stuck) else "crash"
        run.during = client.step
        run.stopped_at, run.callers = crash.pc, " < ".join(crash.chain)
        client.say(f"crash at {crash}")
    except Refused as error:
        run.outcome, run.during, run.stopped_at = "error", client.step, str(error)
    if run.outcome == "clean" and machine.damaged_links():
        run.outcome = "damaged heap"
    return run


def prove(nro: str) -> bool:
    """Show the defect with three driver references and one block that we own."""
    machine = Machine(nro)
    machine.uc.mem_map(ARGUMENTS, 0x1000)
    first = machine.call("av_nvtegra_driver_init")
    machine.call("av_nvtegra_driver_init")
    machine.put(ARGUMENTS, first)
    machine.call("av_buffer_unref", ARGUMENTS)
    kept = machine.get(machine.at("g_driver_state_ref"))
    ours, counter = machine.call("malloc", 24), machine.call("malloc", 48)
    machine.put(ours, counter)
    machine.put(counter + COUNT, 1000, 4)
    machine.call("av_nvtegra_driver_init")
    after = machine.get(counter + COUNT, 4)
    print(f"Build {machine.build[:16]}")
    print(f"  1st decoder opens   it receives the library's own reference, {first:#x}")
    print("  2nd decoder opens")
    print(f"  1st decoder closes  the reference is freed, the library still points to {kept:#x}")
    print(f"  malloc(24)          the allocator gives that block to us: {ours:#x}")
    print(f"  3rd decoder opens   a number in our memory changes from 1000 to {after}")
    return ours == kept and after == 1001


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("nro")
    parser.add_argument("--runs", type=int, default=30, help="heap layouts per case")
    parser.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) // 2))
    parser.add_argument("--csv", type=Path, help="append every run to this file")
    parser.add_argument("--trace", type=int, metavar="SEED", help="follow one alpha.2 run")
    options = parser.parse_args()
    if options.trace is not None:
        run = simulate(options.nro, "alpha.2", options.trace, print)
        print(*(f"{field.name}: {getattr(run, field.name)}" for field in fields(run)), sep="\n")
        return 0

    proved = prove(options.nro)
    print(f"  {'Defect present' if proved else 'Defect not shown'}\n")
    jobs = [(case, seed) for case in CASES for seed in range(1, options.runs + 1)]
    # Several emulators in one process can exhaust Unicorn's reserved memory.
    with ProcessPoolExecutor(options.jobs, max_tasks_per_child=1) as pool:
        runs = list(pool.map(simulate, repeat(options.nro), *zip(*jobs, strict=True)))
    print(
        f"{'App behaviour':42}{'Runs':>5}{'Used freed state':>18}{'Wild writes':>13}{'Failed':>8}"
    )
    for case in CASES:
        rows = [run for run in runs if run.case == case]
        used = sum(run.freed_driver_uses > 0 for run in rows)
        wild = sum(run.wild_updates > 0 for run in rows)
        failed = sum(run.outcome != "clean" for run in rows)
        print(f"{case:42}{len(rows):5}{used:18}{wild:13}{failed:8}")
    for title, value in (("Failures", "stopped_at"), ("Last wild write", "last_wild_write")):
        counts = Counter(getattr(run, value) or "none" for run in runs if run.outcome != "clean")
        print(f"\n{title}: " + ", ".join(f"{name} x{n}" for name, n in counts.most_common()))
    if options.csv:
        new = not options.csv.exists()
        with options.csv.open("a", newline="") as file:
            writer = csv.writer(file, lineterminator="\n")
            if new:
                writer.writerow(field.name for field in fields(Run))
            writer.writerows(astuple(run) for run in runs)
    return 0


if __name__ == "__main__":
    sys.exit(main())

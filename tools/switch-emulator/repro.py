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
DISPLAY_SWEEP = "display sweep, seventeen renderer resets"
DISPLAY_ADAPTIVE = "adaptive display, single natural start"
DISPLAY_STARTS = "twenty passive starts, nineteen renderer resets"
MANUAL_RESTART = "manual renderer restarts during a continuous stream"
DISPLAY_CHECK = "two sessions, reconnect check"
DISPLAY_BANKS = "two sessions, twenty starts each"
DISPLAY_CANCEL = "display sweep, cancelled burst"
DISPLAY_TIMEOUT = "display sweep, interrupted reservation and timeout"
EXTENDED_ARMS = (
    "control", "reserve", "reserve3", "reserve10", "reserve60",
    "redraw", "double", "triple", "double_reserve", "redraw_reserve",
    "drain", "drain_redraw", "drain_reserve",
    "paced_start", "startup_redraw", "startup_reserve", "delayed_start",
)
ADAPTIVE_ARMS = ("reserve", "control", "drain", "drain_redraw", "drain_reserve", "redraw")


@dataclass(frozen=True)
class Policy:
    """What the app does. The defaults are alpha.3 and later."""

    replace: bool = False  # open a new decoder after an interruption, instead of flushing
    clone: bool = False  # hold a cloned AVFrame in each GPU slot, instead of its buffer
    reconnect: bool = False  # end the session at every interruption
    late: bool = False  # and close the old renderer after the next decoder opens
    display_only: bool = False  # keep the decoder and last displayed picture


CASES = {
    "alpha.2": Policy(replace=True, clone=True),
    "alpha.2 with alpha.3 surface references": Policy(replace=True),
    "alpha.2 with alpha.3 decoder reuse": Policy(clone=True),
    "alpha.3": Policy(),
    "alpha.3, reconnecting every time": Policy(reconnect=True),
    "suspend, refresh host, manual resume": Policy(),
    "alpha.23 test 2, seven search sessions": Policy(reconnect=True),
    "alpha.23 test 4, six display resets": Policy(display_only=True),
    "alpha.23 test 5, thirteen display resets": Policy(display_only=True),
    "alpha.23 test 6, rotation": Policy(),
    "alpha.23 test 7, redraw pair": Policy(),
    "alpha.23 test 8, redraw first": Policy(),
    "alpha.23 test 9, redraws across four display resets": Policy(display_only=True),
    "alpha.24, automatic redraws across resyncs": Policy(),
    DISPLAY_SWEEP: Policy(display_only=True),
    DISPLAY_ADAPTIVE: Policy(display_only=True),
    DISPLAY_STARTS: Policy(display_only=True),
    MANUAL_RESTART: Policy(display_only=True),
    DISPLAY_CHECK: Policy(display_only=True),
    DISPLAY_BANKS: Policy(display_only=True),
    DISPLAY_CANCEL: Policy(display_only=True),
    DISPLAY_TIMEOUT: Policy(display_only=True),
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
        self.reserved = None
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
            if self.policy.display_only or self.run.case in (
                "suspend, refresh host, manual resume",
                "alpha.23 test 2, seven search sessions", "alpha.23 test 6, rotation",
                "alpha.23 test 7, redraw pair",
                "alpha.23 test 8, redraw first", "alpha.24, automatic redraws across resyncs",
            ):
                wrapper = {"av_frame_free": "art_frame_free", "av_buffer_unref": "art_buffer_unref"}[function]
                if wrapper in self.m.symbols:
                    function = wrapper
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

    def reserve_image(self) -> None:
        # Dequeuing an image alone must not retire a command slot or a picture.
        assert self.reserved is None and self.pool and self.slots[self.slot]
        self.reserved = (self.retained, self.pool, self.slots.copy())

    def present(self, frame: int) -> None:
        """Follow ar_video_present_nvtegra, without the GPU."""
        if self.reserved is not None:
            assert self.reserved == (self.retained, self.pool, self.slots)
            self.reserved = None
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
        if self.retained != frame:  # redraw pins a surface without consuming the retained AVFrame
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
        # A swapchain can close after an early dequeue without another draw.
        self.reserved = None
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
        if self.policy.display_only:
            self.reserved = None
            driver = self.driver()
            self.retire(0)
            self.retire(1)
            self.clear_imports()
            self.slot = 0
            if not driver or self.driver() != driver or not self.retained:
                raise AssertionError("display reset lost decoder or retained frame")
        elif self.policy.late:
            self.close_decoder()
            self.open_decoder()
            self.close_renderer()
        elif self.policy.reconnect:
            self.end_session()
            if self.run.case == "alpha.23 test 2, seven search sessions" and self.driver():
                raise AssertionError("previous NVTEGRA device survived a search reconnect")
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

    def display_sweep(self) -> None:
        # Model lifetime only. The adaptive case runs one arm per process.
        # Rotate through the interventions across seeds in lieu of GPU timing.
        arms = [ADAPTIVE_ARMS[(self.run.seed - 1) % len(ADAPTIVE_ARMS)]]
        if self.run.case == DISPLAY_SWEEP:
            arms.extend(self.random.sample(EXTENDED_ARMS, k=len(EXTENDED_ARMS)))
        repeats = {"redraw": 1, "double": 2, "triple": 3, "double_reserve": 2, "redraw_reserve": 1}
        # First fresh Present and number of consecutive early dequeues.
        bursts = {
            "reserve": (3, 1), "reserve3": (3, 3), "reserve10": (3, 10),
            "reserve60": (3, 60), "startup_reserve": (1, 8), "drain_reserve": (7, 1),
        }
        driver, decoder = self.driver(), self.decoder
        for index, arm in enumerate(arms):
            if index:
                self.interrupt()
                assert not self.pool and not self.imports and not any(self.slots)
            self.say(f"pass {index + 1}: {arm}")
            # Shorten observation windows, but submit a distinct fresh frame
            # after every reservation, including the last one in a burst.
            start, count = bursts.get(arm, (0, 0))
            rescue = self.run.case == DISPLAY_SWEEP and not index and arm in ("reserve", "control")
            target = max(8, start + count)
            fresh = reserved = 0
            for packet in self.pictures * ((target + len(self.pictures) - 1) // len(self.pictures)):
                self.churn()
                for frame in self.decode(packet):
                    fresh += 1
                    assert self.driver() == driver and self.decoder == decoder
                    if ((arm in ("drain", "drain_redraw", "drain_reserve") and fresh in (3, 5))
                            or (rescue and fresh in (5, 7))):
                        # Prepared the next slot, then omitted this selection.
                        # The last submission stays pinned until its fence.
                        self.retire(1 - self.slot)
                        self.reserve_image()
                        self.release("av_frame_free", frame)
                        continue
                    if fresh == 3:
                        for draw in range(repeats.get(arm, 0)):
                            self.present(self.retained)
                            if arm in ("double_reserve", "redraw_reserve") and draw == 0:
                                self.reserve_image()
                    if ((arm == "startup_redraw" and fresh == 2) or (arm == "drain_redraw" and fresh == 7)
                            or (rescue and fresh == 8)):
                        self.present(self.retained)
                    self.present(frame)
                    if start <= fresh < start + count:
                        self.reserve_image()
                        reserved += 1
            assert reserved == count and fresh >= target and self.reserved is None and self.retained
        assert self.run.decoders == 1 and self.driver() == driver

    def sweep_timeout(self) -> None:
        # Script a disconnect after dequeue, then a fence that never retires.
        # Only the app's own references may go away. Quarantine the renderer
        # until process exit, with no new renderer or decoder.
        assert self.reserved is not None
        driver, pool, slots = self.driver(), self.pool, self.slots.copy()
        self.close_decoder()
        self.release("av_frame_free", self.retained)
        self.retained = 0
        self.step = "exit with quarantined renderer"
        assert driver and self.driver() == driver and self.run.decoders == 1
        assert self.pool == pool and self.slots == slots and self.imports
        for ref in [pool, *slots, *self.imports.values()]:
            if ref:
                assert self.m.owner(self.m.get(ref) + COUNT) == "used"

    def play(self) -> None:
        self.fill_heap()
        self.open_decoder()
        self.show()
        if self.run.case == "suspend, refresh host, manual resume":
            for _ in range(INTERRUPTIONS):
                # Stop feeding the worker. Retirement may race decoder close.
                self.end_session()
                assert not self.driver() and not self.retained and not any(self.slots)
                # Refresh and duplicate resume events never create a device.
                previous = self.run.decoders
                self.churn()
                assert not self.driver() and self.run.decoders == previous
                self.open_decoder()  # explicit Resume
                self.show()
        elif self.run.case in (DISPLAY_CANCEL, DISPLAY_TIMEOUT):
            # Stop partway through consecutive reservations. A normal exit
            # retires the slots, a timeout leaves both held for process exit.
            for packet in self.pictures:
                for frame in self.decode(packet):
                    self.present(frame)
                    self.reserve_image()
            assert self.reserved and self.run.decoders == 1
            if self.run.case == DISPLAY_TIMEOUT:
                self.sweep_timeout()
                return
        elif self.run.case == MANUAL_RESTART:
            driver, decoder = self.driver(), self.decoder
            for i in range(6):
                if i % 2:
                    self.reserve_image()
                retained = self.retained
                self.interrupt()
                assert not self.pool and not self.imports and not any(self.slots)
                assert self.retained == retained and self.reserved is None
                self.present(retained)
                self.show()
                assert self.driver() == driver and self.decoder == decoder and self.run.decoders == 1
        elif self.run.case in (DISPLAY_STARTS, DISPLAY_CHECK, DISPLAY_BANKS):
            for bank in range(1 if self.run.case == DISPLAY_STARTS else 2):
                if bank:
                    # media::play must return with every previous owner gone.
                    self.close_renderer()
                    self.close_decoder()
                    assert not self.driver() and not self.retained and not self.pool
                    assert not self.imports and not any(self.slots)
                    self.open_decoder()
                    self.show()
                driver, decoder = self.driver(), self.decoder
                for _ in range(0 if self.run.case == DISPLAY_CHECK else 19):
                    self.interrupt()
                    assert not self.pool and not self.imports and not any(self.slots)
                    self.show()
                    assert self.driver() == driver and self.decoder == decoder and self.retained
        elif self.run.case in (DISPLAY_SWEEP, DISPLAY_ADAPTIVE):
            self.display_sweep()
        elif self.run.case in ("alpha.23 test 7, redraw pair", "alpha.23 test 8, redraw first"):
            redraw_first = self.run.case == "alpha.23 test 8, redraw first"
            driver, index = self.driver(), 0
            for packet in self.pictures * 3:
                self.churn()
                for frame in self.decode(packet):
                    assert self.driver() == driver and self.retained
                    if index in (3 if redraw_first else 0, 5):
                        self.release("av_frame_free", frame)
                    else:
                        if index in (0 if redraw_first else 3, 6):
                            self.present(self.retained)
                        self.present(frame)
                    index += 1
            assert index >= 7 and self.driver() == driver
        elif self.run.case == "alpha.23 test 9, redraws across four display resets":
            # One natural pass, then stock and redraw passes on new renderers.
            driver = self.driver()
            for index, redraw in enumerate((True, True, False, False, True)):
                if redraw:
                    self.present(self.retained)
                self.show()
                assert self.driver() == driver and self.retained
                if index < 4:
                    self.interrupt()
            assert self.driver() == driver
        elif self.run.case == "alpha.24, automatic redraws across resyncs":
            # The watcher redraws the retained picture mid-stream. A resync
            # flushes the same decoder while redrawn surfaces are still held.
            driver = self.driver()
            for _ in range(INTERRUPTIONS):
                self.present(self.retained)
                self.show()
                self.interrupt()
                self.show()
                assert self.driver() == driver and self.retained
        elif self.run.case == "alpha.23 test 6, rotation":
            # Same device and renderer. Release three selected pictures without
            # submitting them, leaving the last draw and both GPU slots alive.
            driver, retained, slots = self.driver(), self.retained, self.slots.copy()
            omitted = resumed = 0
            for packet in self.pictures * 2:
                self.churn()
                for frame in self.decode(packet):
                    if omitted < 3:
                        self.release("av_frame_free", frame)
                        omitted += 1
                        assert self.driver() == driver and self.retained == retained and self.slots == slots
                    else:
                        self.present(frame)
                        resumed += 1
            assert omitted == 3 and resumed and self.retained and self.driver() == driver
        else:
            for _ in range(13 if self.run.case == "alpha.23 test 5, thirteen display resets" else INTERRUPTIONS):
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

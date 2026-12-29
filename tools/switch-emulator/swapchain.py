"""Reproduce the crash after switching from three display images to two (issue 5).

    python swapchain.py AriaNX.nro
    python swapchain.py AriaNX.nro --trace

deko3d's swapchain and libnx's window code are the release's own. This script stands in
for the app, the GPU and the system's display queue. The queue follows the Android rules
that the Eden emulator documents for the Switch. Real firmware may differ. In particular,
the refusal to allocate a buffer for an empty slot is an assumption: homebrew must supply
its own buffers, and the crash reports show that some call fails here.
"""

from __future__ import annotations

import argparse
import struct
from dataclasses import dataclass

from machine import HEAP, HEAP_SIZE, MODULE, Crash, Machine

WINDOW = HEAP + HEAP_SIZE - 0x10000  # beyond anything the allocator hands out here
CHAIN, IMAGES, FENCE, SLOT = (WINDOW + at for at in (0x1000, 0x2000, 0x3000, 0x3100))
WIDTH, HEIGHT = 1280, 720
ACQUIRE = "_ZN2dk6detail9Swapchain12acquireImageERiRNS0_5FenceE"
RGBA8 = 28  # DkImageFormat_RGBA8_Unorm
WOULD_BLOCK, NO_MEMORY, BAD_VALUE = -11, -12, -22
NEVER = 0xFFFFFFFF
REQUEST, DEQUEUE, QUEUE, CANCEL, CONNECT, DISCONNECT, PREALLOCATE = 1, 3, 7, 8, 10, 11, 14


@dataclass
class Slot:
    state: str = "free"
    buffer: bool = False
    preallocated: bool = False
    frame: int = 0


class Queue:
    """The system's side of the window."""

    def __init__(self, refuse: str):
        self.slots = [Slot() for _ in range(64)]
        self.limit = self.frames = 0
        self.pending: list[tuple[int, int]] = []
        self.shown: int | None = None
        self.refuse = refuse  # which call reports the missing buffer
        self.log: list[str] = []

    def disconnect(self) -> None:
        """Forget every buffer but, as on Eden, keep the preallocated marks."""
        for slot in self.slots:
            slot.state, slot.buffer, slot.frame = "free", False, NEVER
        self.pending, self.shown = [], None

    def preallocate(self, index: int, buffer: bool) -> None:
        self.slots[index] = Slot(buffer=buffer, preallocated=buffer)
        if buffer:
            self.limit = sum(slot.preallocated for slot in self.slots)

    def free(self) -> list[int]:
        return [i for i in range(self.limit) if self.slots[i].state == "free"]

    def dequeue(self) -> tuple[int, int]:
        free = self.free()
        if not free:
            return 0, WOULD_BLOCK
        index = min(free, key=lambda i: self.slots[i].frame)
        slot = self.slots[index]
        if not slot.buffer and self.refuse == "dequeue":
            return index, NO_MEMORY
        slot.state = "dequeued"
        return index, 0

    def request(self, index: int) -> int:
        slot = self.slots[index]
        return 0 if slot.state == "dequeued" and slot.buffer else BAD_VALUE

    def queue(self, index: int, interval: int) -> None:
        self.frames += 1
        self.slots[index].state, self.slots[index].frame = "queued", self.frames
        if not interval:  # the compositor drops older pictures it has not shown
            for old, _ in self.pending:
                self.slots[old].state = "free"
            self.pending = []
        self.pending.append((index, interval))

    def cancel(self, index: int) -> None:
        self.slots[index].state = "free"

    def refresh(self) -> None:
        """One screen refresh: show the next picture and release the last one."""
        if self.pending:
            if self.shown is not None:
                self.slots[self.shown].state = "free"
            self.shown, _ = self.pending.pop(0)
            self.slots[self.shown].state = "acquired"


class Aborted(Exception):
    pass


class Window(Machine):
    """The release's window and swapchain code on top of the modelled queue."""

    def __init__(self, nro: str, refuse: str, trace: bool = False):
        super().__init__(nro)
        self.display, self.trace, self.aborted = Queue(refuse), trace, False
        self.replace("binderTransactParcel", lambda _, code, data, size: self.parcel(code, data))
        self.replace("eventWait", lambda *_: self.wait())
        # deko3d's error call is the last instruction of acquireImage.
        call = self.symbols[ACQUIRE] + 0x28
        offset = (self.get(MODULE + call, 4) & 0x3FFFFFF ^ 1 << 25) - (1 << 25)
        self.symbols["RaiseError"] = call + 4 * offset
        self.replace("RaiseError", lambda *_: self.abort())
        # An NWindow as nwindowCreate leaves it: magic, Binder, then a system event.
        self.put(WINDOW, 0x6E69574E, 4)
        self.uc.mem_write(WINDOW + 8, struct.pack("<??2xiQQ", True, True, 1, 0, WINDOW + 0x800))
        self.uc.mem_write(WINDOW + 32, struct.pack("<II?", 9, 0, False))
        self.put(WINDOW + 64, NEVER, 4)  # cur_slot
        self.put(WINDOW + 76, NEVER, 4)  # format
        self.put(WINDOW + 120, 1, 4)  # swap_interval

    def abort(self) -> None:
        self.aborted = True
        self.reason = [self.name(self.x(30)), *self.callers()]
        self.uc.emu_stop()

    def wait(self) -> int:
        """libnx waits before every dequeue. That sleeps only while no image is free."""
        while not self.display.free():
            self.display.refresh()
        return 0

    def say(self, text: str) -> None:
        if self.trace:
            print("  " + text)

    def parcel(self, code: int, data: int) -> int:
        size, start = struct.unpack("<II", self.uc.mem_read(data, 8))
        body = bytes(self.uc.mem_read(data + start, size))
        at = 8 + (struct.unpack_from("<i", body, 4)[0] + 1) * 2  # after the interface name
        at = (at + 3) & ~3
        first, second = struct.unpack_from("<ii", body.ljust(at + 8, b"\0"), at)
        reply, output = b"", struct.pack("<4I", WIDTH, HEIGHT, 0, 0)
        queue = self.display
        if code == DEQUEUE:
            index, status = queue.dequeue()
            fence = struct.pack("<iii36x", 1, 36, 0)
            reply = struct.pack("<i", index) + fence + struct.pack("<i", status)
            if status != WOULD_BLOCK:
                self.say(f"dequeue: slot {index}, status {status}, limit {queue.limit}")
        elif code == REQUEST:
            status = queue.request(first)
            reply = struct.pack("<ii", 0, status)
            self.say(f"request slot {first}: status {status}")
        elif code == QUEUE:
            # BqBufferInput follows the length and descriptor count. swapInterval is at +44.
            queue.queue(first, struct.unpack_from("<I", body, at + 12 + 44)[0])
            reply = output + struct.pack("<i", 0)
        elif code == CANCEL:
            queue.cancel(first)
        elif code == CONNECT:
            reply = output + struct.pack("<i", 0)
        elif code == DISCONNECT:
            queue.disconnect()
            reply = struct.pack("<i", 0)
            self.say("disconnect")
        elif code == PREALLOCATE:
            queue.preallocate(first, bool(second))
            self.say(f"preallocate slot {first}: {bool(second)}, limit {queue.limit}")
        else:
            raise RuntimeError(f"unexpected display call {code}")
        out = self.x(4)
        self.uc.mem_write(out, struct.pack("<4I", len(reply), 16, 0, 16 + len(reply)) + reply)
        return 0

    def run(self, name: str, *arguments: int) -> int:
        try:
            result = self.call(name, *arguments)
        except Crash:
            if not self.aborted:
                raise
            raise Aborted from None
        return result & 0xFFFFFFFF

    # What the app does.

    def open(self, images: int) -> None:
        """Create a swapchain, as ar_video_open and dkSwapchainCreate do."""
        self.say(f"open {images} images")
        self.uc.mem_write(CHAIN, struct.pack("<4Q", IMAGES + 0x800, 0, CHAIN + 0x20, 0))
        for index in range(images):
            self.put(CHAIN + 0x100 + 8 * index, IMAGES + 0x100 * index)
            self.image(IMAGES + 0x100 * index)
        code = self.run(
            "_ZN2dk6detail9Swapchain10initializeEPvPKPKNS0_5ImageEj",
            CHAIN, WINDOW, CHAIN + 0x100, images,
        )  # fmt: skip
        if code:
            raise RuntimeError("the swapchain did not open")
        self.interval(0 if images == 3 else 1)

    def image(self, at: int) -> None:
        self.uc.mem_write(at, bytes(0x100))
        self.uc.mem_write(at + 8, struct.pack("<III", RGBA8, WIDTH, HEIGHT))
        self.put(at + 72, IMAGES + 0x900)  # its memory block, all zero

    def interval(self, value: int) -> None:
        self.run("_ZN2dk6detail9Swapchain15setSwapIntervalEj", CHAIN, value)

    def frame(self) -> int:
        self.run(ACQUIRE, CHAIN, SLOT, FENCE)
        slot = self.get(SLOT, 4)
        self.run("_ZN2dk6detail9Swapchain12presentImageEiRKNS0_5FenceE", CHAIN, slot, FENCE)
        return slot

    def stream(self, frames: int, late: int | None = None) -> None:
        """Draw one picture per refresh. From frame `late`, draw before the refresh."""
        for index in range(frames):
            self.frames += 1
            if late is None or index < late:
                self.display.refresh()
            self.frame()

    def close(self, images: int, clear: bool) -> None:
        if images == 3:
            self.interval(1)
        self.run("_ZN2dk6detail9SwapchainD1Ev", CHAIN)
        if clear and images == 3:  # the fix in ar_video_close
            self.run("bqSetPreallocatedBuffer", WINDOW + 8, 2, 0)

    def sessions(self, plan: list[tuple[int, int | None]], clear: bool) -> str:
        """Run each (images, late) stream for 1200 pictures, with the menu in between."""
        for number, (images, late) in enumerate(plan):
            self.frames = 0
            try:
                self.open(images)
                self.stream(1200, late)
                self.close(images, clear)
                self.open(2)  # the menu, one picture per refresh
                self.stream(5)
                self.close(2, clear)
            except Aborted:
                chain = " < ".join(self.reason[:3])
                return f"abort in stream {number + 1}, picture {self.frames} ({chain})"
        return "clean"


# Images, then the picture from which the app acquires before the refresh instead of
# after it. Zero is an app without the phase lock. 1000 is a timing slip at about 17 s.
CASES = {
    "three to two, no phase lock": ([(3, 0), (2, 0)], False),
    "three to two, late after 1000": ([(3, 0), (2, 1000)], False),
    "three to two, never late": ([(3, 0), (2, None)], False),
    "two after restarting": ([(2, 0), (2, 0)], False),
    "two to three": ([(2, 0), (3, 0), (3, 0)], False),
    "three to two, slot cleared": ([(3, 0), (2, 0), (3, 0), (2, 1000)], True),
}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("nro")
    parser.add_argument("--trace", action="store_true", help="print the first streams' calls")
    options = parser.parse_args()
    if options.trace:
        window = Window(options.nro, "request", True)
        window.frames = 0
        window.open(3)
        window.stream(4, 0)
        window.close(3, False)
        window.open(2)
        try:
            window.stream(4, 0)
        except Aborted:
            print("  abort: " + " < ".join(window.reason[:3]))
        return
    for refuse in ("dequeue", "request"):
        print(f"missing buffer reported by {refuse}")
        for name, (plan, clear) in CASES.items():
            print(f"  {name:32} {Window(options.nro, refuse).sessions(plan, clear)}")


if __name__ == "__main__":
    main()

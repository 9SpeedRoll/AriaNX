"""Run functions from an AriaNX release on a PC, without a Switch.

FFmpeg, newlib's allocator and the app's decoder shim execute exactly as shipped.
Calls that would reach the kernel, NVDEC or NvMap report success instead, and
FFmpeg's logging is silenced.
"""

from __future__ import annotations

import bisect
import struct
from contextlib import suppress
from pathlib import Path
from threading import Timer

from unicorn import (
    UC_ARCH_ARM64,
    UC_HOOK_CODE,
    UC_HOOK_MEM_INVALID,
    UC_MODE_ARM,
    Uc,
    UcError,
    arm64_const,
)

SYMBOLS = Path(__file__).with_name("symbols")
MODULE = 0xDB1E38000
HEAP, HEAP_SIZE = 0x7E0000000, 0x8000000
STACK, STACK_SIZE = 0x77800000, 0x200000
THREAD, REENT = 0x449A1000, 0x449A4000
RETURN = 0x10000000
TIME_LIMIT = 60  # seconds, for a run that normally takes two
PC, SP = arm64_const.UC_ARM64_REG_PC, arm64_const.UC_ARM64_REG_SP
X = [arm64_const.UC_ARM64_REG_X0 + i for i in range(29)]
X += [arm64_const.UC_ARM64_REG_X29, arm64_const.UC_ARM64_REG_X30]

SUCCEED = """
nvInitialize nvExit nvMapInit nvMapExit nvFenceInit nvFenceExit nvFenceWait nvClose
mmuInitialize mmuExit mmuRequestInitialize mmuRequestFinalize mmuRequestSetAndWait
nvioctlChannel_SetNvmapFd nvioctlChannel_SetSubmitTimeout nvioctlChannel_UnmapCommandBuffer
nvioctlNvmap_Alloc nvioctlNvmap_Free armDCacheFlush armDCacheClean
svcSetMemoryAttribute svcSignalProcessWideKey av_log
""".split()  # noqa: SIM905


class Crash(Exception):
    """The program read, wrote or jumped to memory that does not exist."""

    def __init__(self, machine: Machine, address: int):
        self.address = address
        self.pc = machine.name(machine.uc.reg_read(PC))
        self.chain = machine.callers()
        super().__init__(f"{self.pc} touched {address:#x}")


class Stuck(Crash):
    """A call did not return, for example because a free list became a loop."""


class Machine:
    def __init__(self, nro: str | Path):
        image = Path(nro).read_bytes()
        if image[0x10:0x14] != b"NRO0":
            raise ValueError(f"{nro} is not an NRO")
        self.build = image[0x40:0x60].hex()
        self.load_symbols()
        segments = struct.unpack_from("<6I", image, 0x20)
        bss = struct.unpack_from("<I", image, 0x38)[0]
        self.code = segments[1]
        self.uc = Uc(UC_ARCH_ARM64, UC_MODE_ARM)
        self.uc.mem_map(MODULE, (segments[4] + segments[5] + bss + 0xFFF) & ~0xFFF)
        self.uc.mem_write(MODULE, image)
        self.relocate(image)
        self.uc.mem_map(HEAP, HEAP_SIZE)
        self.uc.mem_map(STACK, STACK_SIZE)
        self.uc.mem_map(THREAD, 0x8000)
        self.uc.mem_map(RETURN, 0x1000)
        # libnx keeps its thread variables at the end of the thread-local block.
        variables = struct.pack("<IIQQQ", 0x21545624, 1, 0, REENT, THREAD + 0x800)
        self.uc.mem_write(THREAD + 0x1E0, variables)
        self.uc.reg_write(arm64_const.UC_ARM64_REG_TPIDRRO_EL0, THREAD)
        self.uc.reg_write(arm64_const.UC_ARM64_REG_CPACR_EL1, 3 << 20)
        self.put(self.at("fake_heap_start"), HEAP)
        self.put(self.at("fake_heap_end"), HEAP + HEAP_SIZE)
        self.bad: int | None = None
        self.uc.hook_add(UC_HOOK_MEM_INVALID, self.invalid)
        self.install_stubs()
        # Unicorn's own timeout adds 15 ms to every call on Windows.
        watchdog = Timer(TIME_LIMIT, self.uc.emu_stop)
        watchdog.daemon = True
        watchdog.start()

    def load_symbols(self) -> None:
        path = SYMBOLS / f"{self.build[:16]}.txt"
        if not path.exists():
            raise FileNotFoundError(f"no symbol map for build {self.build[:16]}, see symbols.py")
        rows = [line.split() for line in path.read_text().splitlines() if line[:1] != "#"]
        self.symbols = {name: int(address, 16) for address, _, name in rows}
        self.extents = sorted((int(a, 16), int(size, 16), name) for a, size, name in rows)

    def relocate(self, image: bytes) -> None:
        module = struct.unpack_from("<I", image, 4)[0]
        at = module + struct.unpack_from("<i", image, module + 4)[0]
        dynamic = {}
        while (entry := struct.unpack_from("<QQ", image, at))[0]:
            dynamic[entry[0]] = entry[1]
            at += 16
        table, size = dynamic.get(36, 0), dynamic.get(35, 0)
        if dynamic.get(8) or not size:
            raise ValueError("expected only packed relative relocations")
        where = 0
        for (entry,) in struct.iter_unpack("<Q", image[table : table + size]):
            if entry & 1:
                slots = [where + 8 * bit for bit in range(63) if entry >> (bit + 1) & 1]
                where += 63 * 8
            else:
                slots, where = [entry], entry + 8
            for slot in slots:
                self.put(MODULE + slot, self.get(MODULE + slot) + MODULE)

    # Memory and registers.

    def get(self, address: int, size: int = 8) -> int:
        return int.from_bytes(self.uc.mem_read(address, size), "little")

    def put(self, address: int, value: int, size: int = 8) -> None:
        self.uc.mem_write(address, (value & (1 << 8 * size) - 1).to_bytes(size, "little"))

    def x(self, index: int) -> int:
        return self.uc.reg_read(X[index])

    def at(self, name: str) -> int:
        return MODULE + self.symbols[name]

    def name(self, address: int) -> str:
        offset = address - MODULE
        index = bisect.bisect_right(self.extents, (offset, 1 << 32, "")) - 1
        if index >= 0:
            start, size, name = self.extents[index]
            if offset <= start + size:
                return f"{name}+{offset - start:#x}"
        return f"{offset:#x}" if 0 <= offset < self.code else f"[{address:#x}]"

    def callers(self, depth: int = 0x200) -> list[str]:
        """Name every word on the stack that follows a call instruction."""
        names = []
        stack = self.uc.mem_read(self.uc.reg_read(SP), depth)
        for (word,) in struct.iter_unpack("<Q", stack):
            inside = 4 <= word - MODULE < self.code and word % 4 == 0
            if inside and self.get(word - 4, 4) >> 26 == 0x25:
                names.append(self.name(word))
        return names

    # Calls.

    def invalid(self, uc, access, address, size, value, data) -> bool:
        self.bad = address
        return False

    def call(self, name: str, *arguments: int) -> int:
        for index, value in enumerate(arguments):
            self.uc.reg_write(X[index], value)
        self.uc.reg_write(X[30], RETURN)
        self.uc.reg_write(SP, STACK + STACK_SIZE - 0x1000)
        self.bad = None
        try:
            self.uc.emu_start(self.at(name), RETURN)
        except UcError as error:
            if self.bad is not None:
                raise Crash(self, self.bad) from None
            where = self.name(self.uc.reg_read(PC))
            raise RuntimeError(f"{error} at {where}, probably an unstubbed system call") from None
        if self.uc.reg_read(PC) != RETURN:
            raise Stuck(self, 0)
        return self.x(0)

    def watch(self, name: str, action) -> None:
        """Run `action` whenever the program enters a function."""
        at = self.at(name)

        def enter(*_):
            # After corruption a pointer can lead nowhere. Let the program fault on it.
            with suppress(UcError):
                action()

        self.uc.hook_add(UC_HOOK_CODE, enter, begin=at, end=at)

    def replace(self, name: str, action) -> None:
        """Run `action` with the first four arguments instead of a function."""

        def enter(*_):
            result = action(*(self.x(i) for i in range(4))) or 0
            self.uc.reg_write(X[0], result)
            self.uc.reg_write(PC, self.x(30))

        at = self.at(name)
        self.uc.hook_add(UC_HOOK_CODE, enter, begin=at, end=at)

    # The hardware that is not there.

    def install_stubs(self) -> None:
        for name in SUCCEED:
            self.uc.mem_write(self.at(name), bytes.fromhex("00008052c0035fd6"))  # return 0
        self.handles, self.mapped, self.jobs, self.clock = 0x100, 0x10000000, 0, 0
        self.replace("nvMapGetFd", lambda *_: 5)
        self.replace("nvOpen", lambda out, *_: self.handle(out))
        self.replace("nvioctlNvmap_Create", lambda fd, size, out, _: self.handle(out))
        self.replace("nvioctlNvmap_GetId", lambda fd, handle, out, _: self.put(out, handle, 4))
        self.replace("nvioctlChannel_GetSyncpt", lambda fd, module, out, _: self.put(out, 7, 4))
        self.replace("nvioctlChannel_MapCommandBuffer", lambda fd, maps, *_: self.map(maps))
        self.replace("nvioctlChannel_Submit", lambda *_: self.submit())
        self.replace("mmuRequestGet", lambda request, out, *_: self.put(out, 500, 4))
        self.replace("av_gettime_relative", lambda *_: self.tick())
        # NVDEC reports errors in memory it shares with FFmpeg. Clear means no error.
        self.watch(
            "nvMapCreate", lambda: self.uc.mem_write(self.x(1), bytes(self.x(2) & 0xFFFFFFFF))
        )

    def handle(self, out: int) -> None:
        self.handles += 1
        self.put(out, self.handles, 4)

    def map(self, maps: int) -> None:
        self.mapped = (self.mapped + 0x1000000) & 0xFF000000
        self.put(maps + 4, self.mapped, 4)

    def submit(self) -> None:
        self.jobs += 1
        fences = self.get(self.uc.reg_read(SP))  # the ninth argument
        self.put(fences, self.jobs, 4)

    def tick(self) -> int:
        self.clock += 4000
        return self.clock

    # newlib's allocator, read from its own headers. A block's size is at +8, its
    # free-list links are at +16 and +24, and the next block's lowest size bit
    # says whether this one is in use.

    def owner(self, address: int) -> str:
        """Say what the allocator is doing with an address."""
        arena = self.at("__malloc_av_")
        if arena <= address < arena + 0x810:
            return "allocator"
        top = self.get(arena + 16)
        if not HEAP <= address < top:
            return "nothing"
        block = HEAP
        while block <= address:
            size = self.get(block + 8) & ~3
            if size < 32 or block + size > top:
                return "unknown"
            if address < block + size:
                return "used" if self.get(block + size + 8) & 1 else "free"
            block += size
        return "unknown"

    def damaged_links(self) -> list[int]:
        """Follow every free list and return the links that are not valid addresses."""
        arena, damaged = self.at("__malloc_av_"), []
        for index in range(2, 128):
            head = arena + 16 * index
            link = self.get(head + 16)
            for _ in range(100000):
                if link == head:
                    break
                if link % 16 or not HEAP <= link < HEAP + HEAP_SIZE:
                    damaged.append(link)
                    break
                link = self.get(link + 16)
        return damaged

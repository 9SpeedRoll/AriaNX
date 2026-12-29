"""Name the functions in a stripped AriaNX release.

Release NROs carry no symbols. Each function from the static libraries is compared
with the release while ignoring the bits a linker fills in. Its relocations then name
what it calls and the data it uses. The app's decoder shim is found through the FFmpeg
calls that only it makes.

    python symbols.py AriaNX.nro libavutil.a libavcodec.a libnx.a libc.a libsysbase.a
"""

from __future__ import annotations

import re
import struct
import sys
from collections import Counter, defaultdict
from hashlib import sha256
from pathlib import Path

from machine import SUCCEED, SYMBOLS

NEEDED = {
    *SUCCEED,
    *"""
    nvMapGetFd nvOpen nvMapCreate nvioctlNvmap_Create nvioctlNvmap_GetId mmuRequestGet
    nvioctlChannel_GetSyncpt nvioctlChannel_MapCommandBuffer nvioctlChannel_Submit
    av_gettime_relative malloc free _malloc_r _free_r __malloc_av_ g_driver_state_ref
    fake_heap_start fake_heap_end
    """.split(),  # noqa: SIM905
}
# Objects on the decoder, allocator and display-queue paths, so that crashes can be named.
TRACED = re.compile(
    r"(buffer|frame|mem|refstruct|hwcontext|hwcontext_nvtegra|nvtegra\w*|decode|avcodec"
    r"|event|native_window|buffer_producer|binder|parcel|dk_swapchain|packet|h2645_parse|hevcdec|hevc_refs|refs|ps|hevc_ps|libc_a-\w*mallocr?|libc_a-freer?)\.o"
)
SHIM = {
    "art_decoder_open": "av_hwdevice_ctx_create",
    "art_decoder_free": "avcodec_free_context",
    "art_codec": "avcodec_find_decoder",
    "art_send": "avcodec_send_packet",
    "art_receive": "avcodec_receive_frame",
}
CALL, PAGE, GOT_PAGE, GOT_SLOT = {282, 283}, 275, 311, 312
OFFSET_SCALE = {277: 0, 278: 0, 284: 1, 285: 2, 286: 3, 299: 4}


def members(path: str):
    data = Path(path).read_bytes()
    at, names = 8, b""
    while at + 60 <= len(data):
        name, size = data[at : at + 16].decode().strip(), int(data[at + 48 : at + 58])
        body = data[at + 60 : at + 60 + size]
        at += 60 + size + size % 2
        if name == "//":
            names = body
        elif name not in ("/", "/SYM64/"):
            if name[1:].isdigit():
                start = int(name[1:])
                name = names[start : names.index(b"/", start)].decode()
            yield name.rstrip("/"), body


def functions(data: bytes):
    """Yield (name, code, [(offset, relocation type, target, addend)]) for an object file."""
    if data[:5] != b"\x7fELF\x02":
        return
    offset = struct.unpack_from("<Q", data, 40)[0]
    count, strings = struct.unpack_from("<HH", data, 60)
    sections = [struct.unpack_from("<IIQQQQIIQQ", data, offset + 64 * i) for i in range(count)]

    def text(table: int, at: int) -> str:
        start = sections[table][4] + at
        return data[start : data.index(b"\0", start)].decode()

    relocations = defaultdict(list)
    for section in sections:
        if section[1] == 4:
            body = data[section[4] : section[4] + section[5]]
            relocations[section[7]] += struct.iter_unpack("<QQq", body)
    for section in sections:
        if section[1] != 2:
            continue
        body = data[section[4] : section[4] + section[5]]
        table = list(struct.iter_unpack("<IBBHQQ", body))
        names = [
            text(strings, sections[entry[3]][0])
            if entry[1] & 15 == 3
            else text(section[6], entry[0])
            for entry in table
        ]
        for name, entry in zip(names, table, strict=True):
            _, info, _, home, start, size = entry
            if info & 15 != 2 or not 0 < home < count or size < 4:
                continue
            code = data[sections[home][4] + start : sections[home][4] + start + size]
            uses = [
                (at - start, kind & 0xFFFFFFFF, names[kind >> 32], addend)
                for at, kind, addend in relocations[home]
                if start <= at < start + size
            ]
            yield name, code, uses


def find(text: bytes, code: bytes, linked: set[int]) -> int | None:
    """Return the only place where every instruction agrees, except the linked ones."""
    words = len(code) // 4
    runs, start = [(0, 0)], 0
    for index in range(words + 1):
        if index == words or index * 4 in linked:
            runs.append((index - start, start))
            start = index + 1
    length, start = max(runs)
    if length < 3:
        return None
    key, hits = code[start * 4 : (start + length) * 4], []
    at = text.find(key)
    while at >= 0 and len(hits) < 2:
        base = at - start * 4
        if base >= 0 and base % 4 == 0 and same(text, base, code, linked):
            hits.append(base)
        at = text.find(key, at + 4)
    return hits[0] if len(hits) == 1 else None


def same(text: bytes, base: int, code: bytes, linked: set[int]) -> bool:
    return all(
        at in linked or text[base + at : base + at + 4] == code[at : at + 4]
        for at in range(0, len(code) & ~3, 4)
    )


def signed(value: int, bits: int) -> int:
    return value - (value >> (bits - 1) << bits)


def targets(image: bytes, base: int, uses: list):
    """Read back the addresses the linker wrote for each relocation."""
    pages = {}
    for at, kind, name, addend in uses:
        word = struct.unpack_from("<I", image, base + at)[0]
        if kind in CALL:
            yield name, base + at + 4 * signed(word & 0x3FFFFFF, 26)
        elif kind in (PAGE, GOT_PAGE):
            pages[name, addend] = ((base + at) & ~0xFFF) + (
                signed((word >> 5 & 0x7FFFF) << 2 | word >> 29 & 3, 21) << 12
            )
        elif (name, addend) in pages and kind == GOT_SLOT:
            slot = pages[name, addend] + ((word >> 10 & 0xFFF) << 3)
            yield name, struct.unpack_from("<Q", image, slot)[0]
        elif (name, addend) in pages and kind in OFFSET_SCALE:
            yield name, pages[name, addend] + ((word >> 10 & 0xFFF) << OFFSET_SCALE[kind]) - addend


def shim(text: bytes, found: dict[str, tuple[int, int]]):
    words = struct.unpack(f"<{len(text) // 4}I", text)
    calls = defaultdict(list)
    for index, word in enumerate(words):
        if word >> 26 == 0x25:
            calls[4 * (index + signed(word & 0x3FFFFFF, 26))].append(index)

    def start(index: int) -> int:
        while words[index] & 0xFFC07FFF != 0xA9807BFD:  # stp x29, x30, [sp, #-n]!
            index -= 1
        return index & ~7  # functions are aligned, and some test an argument first

    opening = start(calls[found["av_hwdevice_ctx_create"][0]][0])
    for name, callee in SHIM.items():
        entry = opening
        if name != "art_decoder_open":
            entries = {start(call) for call in calls[found[callee][0]]} - {opening}
            entry = min(entries, key=lambda index: abs(index - opening))
        end = entry + 8
        while start(end) <= entry:
            end += 8
        yield name, 4 * entry, 4 * (end - entry)


def main(nro: str, *libraries: str) -> None:
    image = Path(nro).read_bytes()
    text = image[: struct.unpack_from("<I", image, 0x24)[0]]
    votes, sizes, traced = defaultdict(Counter), {}, set()
    pending = []
    for library in libraries:
        for member, body in members(library):
            for name, code, uses in functions(body):
                base = find(text, code, {at & ~3 for at, *_ in uses})
                if TRACED.fullmatch(member):
                    traced.add(name)
                sizes.setdefault(name, len(code))
                if base is None:
                    pending.append((name, code, uses))
                    continue
                votes[name][base] += 2
                for target, address in targets(image, base, uses):
                    votes[re.sub(r"^\.(text|bss|data)\.", "", target)][address] += 1
    # Small functions repeat, so accept the address their callers agree on.
    for name, code, uses in pending:
        if votes[name] and same(text, base := best(votes[name]), code, {a & ~3 for a, *_ in uses}):
            for target, address in targets(image, base, uses):
                votes[target][address] += 1
    found = {name: (best(places), sizes.get(name, 8)) for name, places in votes.items() if places}
    found.update((name, (at, size)) for name, at, size in shim(text, found))
    if missing := NEEDED - found.keys():
        sys.exit(f"not found: {', '.join(sorted(missing))}")
    keep = {name for name in found if name in NEEDED | traced | SHIM.keys()}
    # Local Switch packages include a companion nm listing. The guarded
    # decoder reaps its last idle device reference in these release wrappers.
    listing = Path(nro).with_suffix(".symbols")
    if listing.exists():
        names = {parts[2]: int(parts[0], 16) for line in listing.read_text().splitlines()
                 if len(parts := line.split()) == 3 and re.fullmatch(r"[0-9a-fA-F]+", parts[0])}
        for name in ("art_decoder_open", "art_decoder_free", "g_driver_state_ref"):
            if names.get(name) != found[name][0]:
                sys.exit(f"mismatched companion symbols for {name}")
        for name in ("art_frame_free", "art_buffer_unref"):
            if name in names:
                found[name] = (names[name], 8)
                keep.add(name)
    build = image[0x40:0x60].hex()
    rows = sorted((*found[name], name) for name in keep)
    SYMBOLS.mkdir(exist_ok=True)
    with open(SYMBOLS / f"{build[:16]}.txt", "w", newline="\n") as out:
        out.write(f"# {Path(nro).name} build {build[:40]} sha256 {sha256(image).hexdigest()}\n")
        out.writelines(f"{at:07x} {size:x} {name}\n" for at, size, name in rows)
    print(f"{build[:16]}: {len(rows)} of {len(found)} names kept")


def best(places: Counter) -> int:
    return places.most_common(1)[0][0]


if __name__ == "__main__":
    main(*sys.argv[1:])

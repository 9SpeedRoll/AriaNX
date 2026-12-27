# Switch decoder emulator

Runs the decoder, FFmpeg and memory allocator from a real AriaNX release on a PC. It reproduces the memory corruption that crashed 2.0.0-alpha.2.

```sh
pip install unicorn==2.1.4
python tools/switch-emulator/repro.py AriaNX.nro
python tools/switch-emulator/repro.py AriaNX.nro --csv runs.csv
python tools/switch-emulator/repro.py AriaNX.nro --trace 1
```

The full comparison runs six app behaviours on 30 heap layouts each and takes about a minute. The same seed always gives the same result. `--trace` follows one alpha.2 run step by step.

Release files have no function names, so each build needs a map in `symbols/`. Maps for alpha.2, alpha.3 and alpha.21 are included. To add another build, use the libraries it was linked with:

```sh
python tools/switch-emulator/symbols.py AriaNX.nro lib/switch/libavutil.a lib/switch/libavcodec.a \
    <sdk>/libnx/lib/libnx.a <sdk>/devkitA64/aarch64-none-elf/lib/pic/libc.a <sdk>/devkitA64/aarch64-none-elf/lib/pic/libsysbase.a
```

The kernel, NVDEC and GPU are not emulated. Their calls report success, so this cannot test timing, picture output or driver faults.

`clip.hevc` is a synthetic four-picture test pattern, 1280×720, encoded with x265.

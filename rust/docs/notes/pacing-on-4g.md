# How did the four pacing modes compare on 4G?

Extreme averaged 60 fps without skipping a single frame ID, yet it left 96 gaps longer than 50 ms in about half a minute. Smooth brought that down to nine, at the cost of holding pictures longer.

On a connection like this I’d start with **Smooth**, then try **Balanced** if the extra delay bothers you. On a steady local network I’d start with **Low Latency** and compare it with **Extreme**.

## What we measured on the Switch

We ran **Compare all 4 modes** on a handheld Switch over a direct Tailscale connection on 4G, streaming 720p60 HEVC at 11 Mbps with triple buffering enabled. The network round trip sampled during the session was 42 ms, and each mode got five seconds to warm up before about 30 seconds of gameplay.

| Mode | Fresh fps | Mean client time | 99th percentile gap | Gaps over 50 ms | Skipped frame IDs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Extreme | 60.0 | 2.61 ms | 71.37 ms | 96 | 0 |
| Low Latency | 50.2 | 8.98 ms | 70.50 ms | 65 | 298 |
| Balanced | 56.3 | 20.25 ms | 61.14 ms | 33 | 113 |
| Smooth | 57.3 | 38.67 ms | 37.86 ms | 9 | 82 |

Client time runs from submitting a picture to the decoder until the presentation call returns, while a gap measures the time between those returns for successive fresh pictures. A skipped frame ID marks a picture missing from the presented sequence, wherever it went missing.

**Button-to-screen latency is untested.** The client timer stops before we can tell when the screen lit up, so adding the network round trip won’t give you input latency.

## How can 60 fps look uneven?

At 60 fps you’d expect a fresh picture roughly every 16.7 ms, but in Extreme we counted 414 gaps shorter than 8 ms. Several pictures arriving in quick succession after a stall brought the average back up to 60 fps, even though the pause was still visible.

Smooth spread the pictures out more evenly, although its longest gap still reached 133 ms. Each mode ran at a different point in the same session on one development build, so the four modes saw different bursts of traffic.

## What we used the simulations for

A Wi-Fi or 4G hiccup is hard to reproduce on demand, so after a scheduler change we replayed the same timings on a PC to see whether the client stalled or skipped frames.

I haven’t manually reviewed the simulation harness code, but it’s been useful for comparing changes under the same workload. The figures in the table come directly from the Switch recording.

The [replay harness](../../crates/playback/src/telemetry/owner/switch_profile/captures.rs) includes sample timings and synthetic workloads, while the original 4G recording remains private. To replay your own comparison on Windows, capture 60 fps gameplay with the menu closed, then run the following from the repository root with Rust, Python, PowerShell and a Windows FFmpeg SDK installed.

```powershell
python scripts/extract-switch-replay.py comparison.json comparison.trace
./scripts/replay-switch.ps1 -FFmpegRoot C:\ffmpeg -Trace ./comparison.trace
```

Replace `C:\ffmpeg` with the SDK folder containing `include`, `lib` and `bin`. Omit `-Trace ./comparison.trace` to use the bundled examples with that SDK. The [extractor](../../../scripts/extract-switch-replay.py) saves relative timings and summary values, so review the file before sharing it.

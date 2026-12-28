# How did the four pacing modes compare on 4G?

Extreme averaged 60 fps and didn’t skip a single frame ID. It also had 96 gaps longer than 50 ms in about half a minute.

That’s why I’d try **Smooth** first on a connection like this one. If the extra delay bothers you, try **Balanced**. On a steady local network I’d start with **Low Latency** and compare it with **Extreme**.

## What we measured on the Switch

We ran **Compare all 4 modes** on a handheld Switch over a direct Tailscale connection on 4G. The stream was set to 720p60 HEVC at 11 Mbps with triple buffering enabled. We sampled a 42 ms network round trip. Each mode had five seconds to warm up and about 30 seconds of gameplay.

| Mode | Fresh fps | Mean client time | 99th percentile gap | Gaps over 50 ms | Skipped frame IDs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Extreme | 60.0 | 2.61 ms | 71.37 ms | 96 | 0 |
| Low Latency | 50.2 | 8.98 ms | 70.50 ms | 65 | 298 |
| Balanced | 56.3 | 20.25 ms | 61.14 ms | 33 | 113 |
| Smooth | 57.3 | 38.67 ms | 37.86 ms | 9 | 82 |

Client time starts when we submit a picture to the decoder and ends when the presentation call returns. A gap is the time between those returns for successive fresh pictures. A skipped ID means that picture was missing from the sequence we presented. It doesn’t tell us where it went missing.

**Button-to-screen latency is untested.** These numbers don’t tell us when the screen actually lit up. Adding the network round trip to the client time won’t give you input latency either.

## How can 60 fps look uneven?

At 60 fps you’d like a new picture roughly every 16.7 ms. In Extreme we counted 414 gaps under 8 ms. Delivering several pictures in quick succession after a stall brought the average back up to 60 fps. You still had to sit through the stall.

Smooth held pictures longer and delivered them more evenly. It still had a 133 ms gap. Each mode ran at a different point in the session, so the four modes saw different bursts of traffic. This was one development build on one connection.

## What we used the simulations for

On the Switch we couldn’t give each version of the scheduler exactly the same Wi-Fi or 4G hiccup. On a PC we could replay the same timings after a code change and see whether we’d introduced a stall or started skipping frames.

I haven’t manually reviewed the simulation harness code. It’s been useful during development for comparing changes. The table above comes from the Switch recording itself.

The [replay harness](../../crates/playback/src/telemetry/owner/switch_profile/captures.rs) includes sample timings and synthetic workloads. The original 4G recording is private. To replay your own four-mode comparison on Windows, use a 60 fps gameplay capture with the menu closed. From the repository root, with Rust, Python, PowerShell and a Windows FFmpeg SDK installed, run

```powershell
python scripts/extract-switch-replay.py comparison.json comparison.trace
./scripts/replay-switch.ps1 -FFmpegRoot C:\ffmpeg -Trace ./comparison.trace
```

Replace `C:\ffmpeg` with the SDK folder containing `include`, `lib` and `bin`. Omit `-Trace ./comparison.trace` to use the bundled examples. The [extractor](../../../scripts/extract-switch-replay.py) saves relative timings and summary values. Review any file before sharing it.

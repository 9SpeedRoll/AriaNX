# Why the stream paused every 7.26 seconds

In one Switch test with an Apollo host, the picture froze roughly every 7.26 seconds, with the longest pause lasting about a second. The pauses occurred in all four frame pacing modes. The timing points to an interruption on the host side, though the exact cause remains unknown.

## What the Switch recorded

Each comparison ran for 30 seconds per mode at 720p60 HEVC and 11 Mbps. A freeze counted when more than half a second passed between the last packet of one video frame and the first packet of the next. The five-second warmup before each mode was excluded.

| Host | Freezes in two minutes | Longest gap between packets |
| --- | ---: | ---: |
| Apollo | 16 | 1,006 ms |
| Rubylight on another PC, same Switch build | 0 | 93 ms |
| Rubylight with the original host name, later Switch build | 0 | 123 ms |

The Apollo run had four pauses in each mode. Within each mode, consecutive pauses started 7.24 to 7.28 seconds apart. During the gaps, the sender’s video timestamps advanced by nearly the full duration of the pause, yet the frame numbers remained consecutive. The Switch had no new picture to display.

## Why the benchmark says “Waiting for video”

Just before each pause, a small frame arrived without a host processing time. Its timestamp was close to the previous frame’s send time, consistent with the host repeating a still picture. Using that timestamp to measure network delay could make the packet look late.

That’s why the [benchmark test for missing host timing](../../crates/benchmark/tests/cause.rs) expects **Waiting for video** in this case. The label describes what the Switch observed and leaves the cause open.

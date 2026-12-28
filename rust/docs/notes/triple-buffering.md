# Why we sometimes draw the same picture twice

Drawing a 720p picture on the handheld Switch took about 1 ms of GPU time. In one of our recordings the GPU was waiting about 20 ms before it could even start.

I’d assumed that once we’d asked for three display images we’d be using all three. When we logged the image number for each picture we kept seeing `0, 1, 0, 1`.

## What happened after a Wi-Fi hitch

With two images in use, the wait was initially about 4 ms. One picture arrived after a 34 ms gap. The next four presents were roughly 12.7 ms apart while the client caught up. After that the wait settled at about 20 ms and stayed there for the remaining 12.6 seconds.

The interesting bit was that we were back to presenting a picture every 16.7 ms. The stream looked like 60 fps in the counters, but we’d picked up a refresh’s worth of delay. The display queue’s `consumer_running_behind` flag stayed clear throughout.

## The workaround

We kept a reference to the last picture and drew it once more just before submitting the next one. That got the third image into rotation without dropping a decoded picture.

We tried this over Wi-Fi at 720p60 HEVC, 12.5 Mbps, using Low Latency. We kept the host session and decoder running and reopened the renderer between passes. The first pass used the original renderer, so I’ve left it out of the comparison.

| Pass | Extra draw | Median GPU wait before | Median GPU wait after | 99th percentile after |
| --- | --- | ---: | ---: | ---: |
| 2 | Yes | 4.27 ms | 0.34 ms | 0.69 ms |
| 3 | No | 20.27 ms | 20.20 ms | 21.57 ms |
| 4 | No | 3.67 ms | 18.78 ms | 22.01 ms |
| 5 | Yes | 4.47 ms | 0.34 ms | 0.48 ms |

We measured five seconds before the trigger and nine seconds after it. On passes 3 and 4 we recorded the same trigger and left the renderer alone. Pass 3 was already a refresh behind when we started measuring.

The extra draw didn’t fix late packets. One of the redraw passes had a 214 ms gap. What changed was that the GPU wait went back to about 0.3 ms afterwards.

## When it runs

At 60 fps on a 60 Hz screen, AriaNX watches for about a second of two images alternating. It can then submit one extra draw. There’s a ten-second cooldown and it gives up after three unsuccessful attempts. At 30 fps there’s already a spare refresh between pictures, so we leave it alone.

You can try **Settings → Performance → Display → Disable triple buffer** and reconnect. That changes the image count as well as disabling the redraw, so it won’t isolate the effect of the extra draw.

[Image rotation code](../../crates/client/src/image_rotation.rs) · [What we saw on camera](measuring-latency.md)

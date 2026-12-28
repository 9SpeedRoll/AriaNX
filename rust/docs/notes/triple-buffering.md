# Why we sometimes draw the same picture twice

In one handheld recording, the GPU spent about 1 ms drawing each 720p picture, but it sometimes had to wait about 20 ms before it could start.

Even with triple buffering enabled, the display kept alternating between two images. We’d asked for three, yet the image numbers in the log kept repeating the same sequence, `0, 1, 0, 1`.

## What happened after a Wi-Fi hitch

The GPU was initially waiting about 4 ms when a picture arrived after a 34 ms gap. As the client caught up, it submitted the next four pictures roughly 12.7 ms apart, then the GPU wait settled at about 20 ms for the remaining 12.6 seconds.

By then a new picture was going out every 16.7 ms again, so the counters showed 60 fps even though the stream was running a full refresh behind. The display queue’s `consumer_running_behind` flag stayed clear throughout.

## The workaround

To [bring the third image back into rotation](../../crates/client/src/image_rotation.rs), we held on to the last picture and drew it once more just before submitting the next one. That let the client keep every decoded picture.

We tested over Wi-Fi at 720p60 HEVC and 12.5 Mbps, using Low Latency. Between passes we reopened the renderer, keeping the host session and decoder running. The comparison starts at pass 2 because the first pass used the original renderer.

| Pass | Extra draw | Median GPU wait before | Median GPU wait after | 99th percentile after |
| --- | --- | ---: | ---: | ---: |
| 2 | Yes | 4.27 ms | 0.34 ms | 0.69 ms |
| 3 | No | 20.27 ms | 20.20 ms | 21.57 ms |
| 4 | No | 3.67 ms | 18.78 ms | 22.01 ms |
| 5 | Yes | 4.47 ms | 0.34 ms | 0.48 ms |

Each pass covers five seconds before the trigger and nine seconds after it. On passes 3 and 4 the client logged the trigger without drawing an extra picture, and pass 3 was already a refresh behind when measurement started.

One of the redraw passes still had a 214 ms gap when packets arrived late, but the GPU wait dropped back to about 0.3 ms afterwards.

## When it runs

At 60 fps on a 60 Hz screen, AriaNX can submit an extra draw after about a second of seeing the same two images alternate. It waits ten seconds before trying again and stops after three unsuccessful attempts. At 30 fps, there’s already a spare refresh between pictures, so the client skips the extra draw.

To try two images, turn on **Settings → Performance → Display → Disable triple buffer** and reconnect. This also turns off the redraw, so you’ll be comparing both changes at once.

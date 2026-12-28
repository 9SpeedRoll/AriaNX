# How far behind the PC monitor is the Switch?

In one handheld test, the Switch showed the same picture about one 60 Hz refresh after the PC monitor. That’s the difference between the two displays, measured from a single camera recording. **Button-to-screen latency is untested.**

To see how much of the wait in the [renderer](triple-buffering.md) showed up on screen, we streamed a timer from the PC to the Switch and filmed both screens together in slow motion.

To repeat the test, download the [HTML latency timer (`latency-timer.html`)](../../../scripts/latency-timer.html), open it in a browser on the host PC and click the page to go full screen. Stream the desktop to the Switch, then record both screens in the same shot.

## Reading the timer

Pause the recording and subtract the time on the Switch from the time on the monitor. The last digit can be hard to read in motion, so the timer also has a row of 20 squares, with a different square lighting up every 10 ms and the pattern repeating every 200 ms.

The [analysis script](../../../scripts/switch-camera-lag.py) tracks each screen separately as the camera moves, measures the brightness of the squares and shifts one set of readings against the other until they line up. Repeating that calculation over 0.2-second windows shows how much the delay varied during each clip.

| Handheld test | Read by eye | Best fit over the clip | Range across windows |
| --- | ---: | ---: | ---: |
| Two images, normal sync | 50 ms | 46 ms | 44.5–47.5 ms |
| Three images, swap interval 0 | 33–34 ms | 36 ms | 35.5–37 ms |
| Later build with automatic redraw enabled | 16–17 ms | 17.5 ms | 16–18.5 ms |

At 60 Hz, those results work out to roughly three, two and one refreshes respectively. The script tries offsets in 0.5 ms steps, but the camera captured a frame only every 8.3 ms, so the extra decimal places are useful for comparing fits rather than judging sub-millisecond differences.

## What we’d repeat

The first two clips were filmed minutes apart, with both the image count and swap interval changing between runs. The third came about 17 hours later, on a newer build, with 4.9 seconds of usable footage and no record of the pacing mode or network settings. That makes it hard to tell how much of the improvement came from the redraw alone.

To isolate the effect of the redraw, I’d keep three images and swap interval 0 throughout, then alternate between redraw on and off in the same session. I’d also repeat the test with a moving game scene, since a timer on a black background is easy to encode.

If you try this yourself, keep both screens in the same shot and check a few frames by eye, as starting the grid one square over shifts the result by 10 ms.

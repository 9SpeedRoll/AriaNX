# How far behind the PC monitor is the Switch?

**Button-to-screen latency is untested.** We measured how much later the same picture appeared on the handheld Switch than on the PC monitor.

We opened a [timer page](../../../scripts/latency-timer.html) on the PC, streamed the desktop to the Switch and filmed both screens together in slow motion. This gave us a way to check whether a shorter wait in the [renderer](triple-buffering.md) actually showed up on screen.

## Reading the timer

The easiest way to do this is to pause the video and subtract the number on the Switch from the number on the monitor. The last digit was often blurred, so we also put 20 squares below the timer. A different square lights up every 10 ms, repeating every 200 ms.

The [analysis script](../../../scripts/switch-camera-lag.py) tracks each screen separately to allow for camera movement. It measures the brightness of each square, then shifts the two sets of readings against each other to find the best match. We repeated the calculation in 0.2 second windows to check whether the delay drifted during a clip.

| Handheld test | Read by eye | Best fit over the clip | Range across windows |
| --- | ---: | ---: | ---: |
| Two images, normal sync | 50 ms | 46 ms | 44.5–47.5 ms |
| Three images, swap interval 0 | 33–34 ms | 36 ms | 35.5–37 ms |
| Later build with automatic redraw enabled | 16–17 ms | 17.5 ms | 16–18.5 ms |

I’d read those as roughly three, two and one refreshes at 60 Hz. The script tries offsets half a millisecond apart, but the video we analysed only had a frame every 8.3 ms or so. The decimal places make the results look more precise than they are.

## What we’d repeat

The first two clips were filmed minutes apart. We changed both the image count and swap interval. The last clip was filmed about 17 hours later on a newer build and had 4.9 seconds of usable footage. We didn’t record the pacing mode or network settings for that clip. We can’t say how much of the improvement came from the redraw alone.

For a better comparison I’d keep three images and swap interval 0 throughout, alternate redraw on and off in the same session, and repeat it with a moving game scene. A timer on an otherwise black screen is fairly easy to encode.

If you try this yourself, keep both screens in the same shot. Check a few frames by eye before trusting the script. Starting the grid one square over shifts the answer by 10 ms.

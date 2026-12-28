# Why AriaNX sometimes crashed on reconnect

One crash showed up while we were initialising the renderer. Another showed up while freeing an audio packet. Both went away after we changed how we handled the video decoder.

The part I’d missed was that closing a decoder doesn’t necessarily close the hardware device. The last picture may still be on screen. The renderer can also hold on to the pool of surfaces the decoder was using. Either reference is enough to keep the old device alive.

## What we changed

Originally we’d reopen the decoder after an interruption. In most cases we were opening it again with exactly the same settings.

We now flush the decoder and reuse it. If the codec, resolution or frame rate changes, we end the session. Before opening another NVTEGRA device we check that the previous one has been released. If a GPU timeout prevents cleanup, we exit the app.

We still wait for the GPU to finish with a picture before releasing it. That wait was already present in the build that crashed. A GPU fence tells us when it’s safe to release a surface. It can’t tell us whether anything else still owns the device.

## How we checked

Several changes went in together, so a few successful streams didn’t tell us which one had fixed it. We replayed the old and new decoder lifetimes on a PC using the same FFmpeg code. Changing how the renderer held a picture still left us with failures. Keeping one decoder for the stream stopped them in the replay.

The evidence points to a reference lifetime bug in the Switch NVTEGRA backend bundled with FFmpeg. We worked around it in the client. The FFmpeg library itself hasn’t changed.

The replay simulated successful hardware calls. It couldn’t tell us what the GPU was doing on the Switch, and the console crash reports only showed where the heap damage was detected.

If you see a similar crash, please mention whether the stream had just stalled, reconnected or changed resolution. That’s useful even if the crash happened a few seconds later.

[Decoder device management](../../crates/decoder/native/decoder.c) · [Playback and resync tests](../../crates/playback/src/player.rs)

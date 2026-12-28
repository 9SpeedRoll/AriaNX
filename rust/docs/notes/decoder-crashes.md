# Why AriaNX sometimes crashed on reconnect

AriaNX would sometimes crash on reconnect, either while setting up the renderer or while freeing an audio packet. In both cases, the fix was to change how long the video decoder stayed open.

[Closing the decoder](../../crates/decoder/native/decoder.c) can leave the hardware device alive, even if the last picture has already made it to the screen. The renderer can still be holding that picture or the pool of surfaces it came from, and either one keeps a reference to the device.

## What we changed

After a stream interruption, AriaNX used to reopen the decoder, usually with exactly the same settings. Now it [flushes the existing decoder](../../crates/playback/src/player.rs) and carries on using it, ending the session if the codec, resolution or frame rate changes.

Before opening another NVTEGRA device, AriaNX releases the decoder, its pictures and the renderer’s surface pool, then checks that the previous device is gone. If a GPU timeout prevents cleanup, the app exits.

The old code already waited for a GPU fence before releasing a picture. That tells us when the GPU has finished using the surface, but another part of the client can still hold a reference to it.

## How we checked

The Switch crash reports showed where the client detected heap damage, which could be several seconds after it happened. To narrow down the cause, we replayed the old and new decoder lifetimes on a PC, using the same FFmpeg code and simulating successful hardware calls.

Changing how the renderer held a picture still produced failures in the replay, while keeping one decoder open for the whole stream stopped them. That points to a reference lifetime problem in the bundled FFmpeg NVTEGRA backend, so the workaround lives in the client and leaves FFmpeg unchanged.

If you see a similar crash, please mention any stall, reconnect or resolution change in the few seconds leading up to it.

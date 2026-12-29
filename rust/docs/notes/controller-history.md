# How a quick tap gets lost between polls

Hold Y, let go for 5 ms, then press it again. At 125 Hz the client reads the controller every 8 ms, so it can see Y held on both sides of the tap. Even if the Switch recorded the release, reading only the latest state loses it.

Microsoft’s [GameInput example for GetNextReading](https://learn.microsoft.com/en-us/gaming/gdk/docs/reference/input/gameinput/interfaces/igameinput/methods/igameinput_getnextreading) shows how to keep the last reading and walk forward through the changes since then. On Switch, libnx returns the newest samples first, so AriaNX processes the [controller history](../../crates/pad/src/lib.rs) in reverse order before sending the current state.

A [short mouse swipe](../raw-usb-mouse.md#why-a-1-khz-mouse-can-feel-different) can lose distance for the same reason. A mouse reports how far it moved since the last report. A stick reports where it is now. If you nudge the stick right and let it spring back between reads, the latest position alone gives no hint that it moved.

## What the replay caught

In a [Windows simulation](../../crates/client/src/playing_input/tests/timing.rs) with a controller reporting every 5 ms, the timing of the release varied relative to the client’s polls. At 125 Hz, reading the latest state caught 25 of 40 releases. Reading the history caught all 40.

A longer gap shows where that stops helping. When the simulation paused the 250 Hz reader for 16 ms, the client recovered all 20 of the 10 ms releases it previously missed, but the release and the next press arrived together. A simulated game checking the current state once per frame at 60 FPS missed all 20. Holding the release open would delay the next press.

The [sender queue test](../../crates/stream/native/controller_queue_test.c) covers a second place where input can disappear. While the sender is busy, it can combine stick positions moving in the same direction, but it now keeps trigger presses and releases, stick reversals and returns to centre separate.

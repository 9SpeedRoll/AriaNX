# Raw USB mouse input on Switch

Use this option when a USB mouse is plugged into the Switch, for example through the dock while streaming your PC desktop. It starts off. AriaNX reads compatible USB HID reports while a session is active.

1. Open **Controls & Input**, enable **Raw USB mouse** and save with **+**.
2. Start a desktop stream. Unplug and reconnect the mouse to the Switch so AriaNX can claim it.
3. Check movement, left and right click, and the wheel in a scrollable window. Try a game that accepts relative motion if that is your intended use.

If the mouse stays in the waiting state, reconnect it after the stream starts. If the report layout is unsupported, disable the option and save to return to standard input. After ending the stream, the normal profile writes device and report counters to `sdmc:/switch/AriaNX/usb-mouse.txt`. Include the mouse model and these counters when reporting compatibility issues.

[Aria Link](../usb-companion/README.md) uses the console’s USB-C port to connect the Switch directly to a PC. For docked mouse use, stream over Ethernet or Wi-Fi.

## Why a 1 kHz mouse can feel different

I noticed that fast swipes with a 1,000 Hz mouse sometimes fell short on the Switch. Reading the mouse directly helped. We didn’t record the mouse, Switch and PC together, so I can’t say exactly where the movement went missing or how much we lost.

A relative mouse reports how far it moved since its last report. At 1,000 Hz it can send a report every millisecond. What happens if you only read the latest one?

Here’s a simplified example from our [input test](../crates/pad/tests/hid/feedback.c). The left button starts out released.

| Sample | Movement to the right | Left button |
| --- | ---: | --- |
| First | 9 counts | Down |
| Second | 9 counts | Down |
| Third | 9 counts | Up |

Read only the latest state and you get 9 counts with the button up. Add all three movements together and you get the full 27 counts, but you’ve still lost the drag. We want **18 counts with the button down, then 9 with it up**. Turning up the sensitivity won’t fix that.

AriaNX already reads the Switch’s mouse history in order and splits movement at button changes. Raw USB goes a step further. A separate worker reads the mouse’s USB reports directly. While the mouse is captured, the gameplay thread aims to check for input every millisecond. It can miss that deadline under load, and several reports can still become one event on the PC.

## How we tested it

The [gameplay timing harness](../crates/client/src/lifecycle/gameplay.rs) uses a simulated input device and varies how much work each frame takes. It measures how long a simulated input waits for the client to read it. It can’t count reports lost on a real USB connection or tell you when the pointer moved on screen.

I haven’t manually reviewed the simulation harness code. It’s been useful during development for comparing changes under the same workload.

In one Windows run with simulated raw capture, the average wait was 0.81 ms with 2 ms of frame work. It rose to 3.65 ms with 12 ms of frame work. The 99th percentile rose from 2.21 to 11.98 ms. This uses the PC’s clock, so the results vary with machine load. To run it separately from the rest of the tests, open a terminal in `rust/` and run

```powershell
cargo test --locked -p artemis-client --lib gameplay_timing_replay -- --ignored --nocapture --test-threads=1
```

To try it yourself, keep the mouse DPI, host pointer settings and in-app speed fixed. Compare a fast swipe over the same distance, a short drag and a small change of direction with raw input off and on. Check that AriaNX has captured the mouse before the second run.

See the [Switch capture worker](../switch/rawmouse.c) and [Rust input handling](../crates/client/src/raw_mouse.rs).

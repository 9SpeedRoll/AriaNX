# Raw USB mouse input on Switch

Use this option when a USB mouse is plugged into the Switch, for example through the dock while streaming your PC desktop. It starts off. AriaNX reads compatible USB HID reports while a session is active.

1. Open **Controls & Input**, enable **Raw USB mouse** and save with **+**.
2. Start a desktop stream. Unplug and reconnect the mouse to the Switch so AriaNX can claim it.
3. Check movement, left and right click, and the wheel in a scrollable window. Try a game that accepts relative motion if that is your intended use.

If the mouse stays in the waiting state, reconnect it after the stream starts. If the report layout is unsupported, disable the option and save to return to standard input. After ending the stream, the normal profile writes device and report counters to `sdmc:/switch/AriaNX/usb-mouse.txt`. Include the mouse model and these counters when reporting compatibility issues.

[Aria Link](../usb-companion/README.md) uses the console’s USB-C port to connect the Switch directly to a PC. For docked mouse use, stream over Ethernet or Wi-Fi.

## Why a 1 kHz mouse can feel different

A USB mouse reports how far it moved since its previous report. If an input path keeps only the newest movement, a fast swipe can fall short. Increasing sensitivity also scales slow movements and cannot recover a missed click.

See the [Switch capture worker](../switch/rawmouse.c) and [Rust input handling](../crates/client/src/raw_mouse.rs).

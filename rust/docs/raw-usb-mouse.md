# Raw USB mouse input on Switch

Use this option when a USB mouse is plugged into the Switch, for example through the dock while streaming your PC desktop. It starts off. AriaNX reads compatible USB HID reports while a session is active.

1. Open **Controls & Input**, enable **Raw USB mouse** and save with **+**.
2. Start a desktop stream. Unplug and reconnect the mouse to the Switch so AriaNX can claim it.
3. Check movement, left and right click, and the wheel in a scrollable window. Try a game that accepts relative motion if that is your intended use.

If the mouse stays in the waiting state, reconnect it after the stream starts. If the report layout is unsupported, disable the option and save to return to standard input. After ending the stream, the normal profile writes device and report counters to `sdmc:/switch/AriaNX/usb-mouse.txt`. Include the mouse model and these counters when reporting compatibility issues.

[Aria Link](../usb-companion/README.md) uses the console’s USB-C port to connect the Switch directly to a PC. For docked mouse use, stream over Ethernet or Wi-Fi.

## Why a 1 kHz mouse can feel different

If the client reads only the last of four USB mouse reports, **three out of four get dropped**. Each report contains just the movement since the previous one. At a steady speed, the PC gets a quarter of the movement instead of the sum of all four reports.

On a docked Switch, even slow mouse movements can feel inconsistent. A mouse set to 1600 DPI can feel like 400 DPI, with a noticeable loss of resolution. Turning up the sensitivity can’t recover the missing movement.

AriaNX reads the Switch’s mouse history in order and adds up movement between button changes. If you move 18 counts with the button down and another 9 after releasing it, the PC gets an [18-count drag followed by 9 counts of movement](../crates/pad/tests/hid/feedback.c).

With **Raw USB mouse** enabled, a separate worker reads reports directly from the mouse. The gameplay thread checks for input roughly every millisecond while the mouse is captured. It can take longer under load.

See the [Switch capture worker](../switch/rawmouse.c) and [Rust input handling](../crates/client/src/raw_mouse.rs).

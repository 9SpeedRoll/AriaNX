# Raw USB mouse input on Switch

If you’ve plugged a USB mouse into the Switch or its dock, you can have AriaNX read compatible USB HID reports directly during a stream. This option is off by default.

1. Open **Controls & Input**, enable **Raw USB mouse** and save with **+**.
2. Start a desktop stream. Unplug and reconnect the mouse to the Switch so AriaNX can claim it.
3. Check movement, left and right click, and the wheel in a scrollable window. Try a game that accepts relative motion if that is your intended use.

If the mouse stays in the waiting state, reconnect it after the stream starts. If the report layout is unsupported, disable the option and save to return to standard input. After ending the stream, the normal profile writes device and report counters to `sdmc:/switch/AriaNX/usb-mouse.txt`. Include the mouse model and these counters when reporting compatibility issues.

[Aria Link](../usb-companion/README.md) uses the console’s USB-C port to connect the Switch directly to a PC. For docked mouse use, stream over Ethernet or Wi-Fi.

## Why a 1 kHz mouse can feel different

A relative mouse reports movement since its last report, so if the client reads only the last of four reports, **three out of four get dropped**. At a steady speed, the PC receives only a quarter of the movement.

On a docked Switch, a mouse set to 1600 DPI can feel like 400 DPI, with a noticeable loss of resolution even during slow movements. Turning up the sensitivity makes each step bigger, but the missing steps are still gone.

AriaNX reads the Switch’s mouse history in order and adds up movement between button changes. If you move 18 counts with the button down and another 9 after releasing it, the PC gets an [18-count drag followed by 9 counts of movement](../crates/pad/tests/hid/feedback.c).

With **Raw USB mouse** enabled, a [separate worker](../switch/rawmouse.c) reads reports directly from the mouse, while the gameplay thread aims to check for input every millisecond during capture. Under load, those checks can take longer. The [controller history](notes/controller-history.md) handles a similar problem when a button is released and pressed again between polls.

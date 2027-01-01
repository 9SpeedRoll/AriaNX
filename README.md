# AriaNX for Nintendo Switch

AriaNX is a **Moonlight-compatible client written in Rust**. It streams games and desktop applications from your PC to your Nintendo Switch. It uses Moonlight’s [moonlight-common-c](extern/moonlight-common-c) library, an open-source C implementation of NVIDIA’s GameStream protocol developed through reverse engineering.

**[Download latest beta](https://github.com/9SpeedRoll/AriaNX/releases)** · [Install and pair](#install-and-pair) · [Troubleshooting](rust/docs/developer-options.md)

## What AriaNX adds to Artemis-Switch and Moonlight-Switch

AriaNX builds on those clients with a focus on **speed and responsiveness**. The Switch handles controller input, video decoding and presentation on separate paths so a busy frame doesn’t have to hold up the next input report.

- **Tune for low input lag and low latency.** Try Low Latency or Extreme for a faster response. Compare all four [frame pacing modes](#choose-frame-pacing) on the same scene to see the trade-off between delay and smooth motion.
- **[Raw USB mouse input](rust/docs/raw-usb-mouse.md).** Read movement, buttons and scrolling directly from a compatible USB mouse. [Why a 1 kHz mouse can feel off in the original client](rust/docs/raw-usb-mouse.md#why-a-1-khz-mouse-can-feel-different).
- **[Aria Link](rust/usb-companion/README.md).** Stream video, audio and controls directly from a Windows PC with a USB-enabled build. Use Aria Link 0.0.1 for Windows x64 and a **USB 3 data cable** rated for 5 Gbps or faster, with USB-C at the Switch end. Windows 10 and 11 can set up WinUSB automatically. Linux is untested.
- **[Host extensions](#host-extensions).** With a compatible Rubylight host, the Switch can report when frames are ready so the PC can adjust when it captures the next picture. This experimental feature is off by default.
- **Optimized Tailscale networking.** The built-in tunnel passes video, audio and controls to Moonlight through memory queues, saving a local UDP send and receive per packet. On the network side, the Switch can read up to 16 datagrams in one call and send queued input between batches. [Set up remote play](#connect-away-from-home).

### Host extensions

Rubylight extensions are temporarily disabled pending hardware testing. Standard streaming remains available. The setup notes below apply to versions with phase feedback enabled.

**Rubylight phase lock** aims to reduce the time a decoded picture waits for the Switch display. In AriaNX, turn on **Settings → Performance → Host extensions → Rubylight phase lock**, save with **+** and reconnect. Use **Extreme** or **Low Latency** at **60 FPS**.

[Rubylight enables Display phase lock by default](https://github.com/RamazanKara/Rubylight/blob/main/docs/picture-and-smoothness.md#smooth-motion). If you previously disabled it, check **Settings → Picture → Frame pacing → Display phase lock** on the PC and any overrides for the Switch or game. For a 60 FPS stream, run the game above 60 FPS so Rubylight has room to adjust capture timing. If Rubylight’s frame limiter caps the game at 60 FPS, turn it off for this test.

On the Switch, active **VSync-aligned pacing** pauses phase feedback. To test phase lock by itself, turn that setting off. If feedback still stays idle, try turning off **Settings → Performance → Display → Use triple buffering**. With three images available, the Switch may rarely wait long enough to trigger feedback.

The Switch estimates refresh timing from display buffer availability. Feedback starts only if the host supports it and frames consistently wait at least 10 ms on average for about three seconds. The host decides whether to shift capture timing. Adjustments can cause a brief hitch. Other hosts, Balanced and Smooth keep their usual behavior.

**Connection test.** On a connected PC, open **Host settings → Test connection** to run an optional, cancellable pre-stream network check before starting a game. It sends ten HTTP `/serverinfo` probes to measure average host response time, consecutive-probe jitter and failed requests, and—when a paired Rubylight host advertises `BandwidthProbeVersion`—runs one paired HTTPS `/bandwidth-probe` download to estimate usable throughput and suggest a lower bitrate (80% of measured speed with a 2 Mbps floor, never raising your saved limit). Normal launches never run the test, and saved settings or profiles are never modified; choosing **Use for next stream** applies the suggested bitrate only to the next eligible stream. Hosts without a bandwidth endpoint still report latency, jitter and failed requests with a clear note. These measurements cover the network path to the host only and are separate from local GPU presentation latency and **Compare all 4 modes**.

## On the Switch

Select a preview to see the full 720p screen. The illustrations, hosts and performance readings are simulated.

| Aria Dark | Aria Light |
| --- | --- |
| **Applications**<br>[![Browse apps in Aria Dark](rust/docs/images/apps.png)](rust/docs/images/apps.png) | **Aria Link**<br>[![Connect directly over USB in Aria Light](rust/docs/images/aria-light.png)](rust/docs/images/aria-light.png) |
| **Raw USB mouse**<br>[![Enable raw USB mouse input](rust/docs/images/mouse.png)](rust/docs/images/mouse.png) | **Performance settings**<br>[![Choose the FPS badge and its position](rust/docs/images/performance.png)](rust/docs/images/performance.png) |

| During play | In the stream menu |
| --- | --- |
| **Mini overlay**<br>[![FPS and estimated delay on one line](rust/docs/images/badge.png)](rust/docs/images/badge.png) | **Stream Performance**<br>[![Frame times, GPU wait and Wi-Fi signal strength](https://github.com/user-attachments/assets/a0b54c5d-d49e-467e-abbb-68ff66263a43)](https://github.com/user-attachments/assets/a0b54c5d-d49e-467e-abbb-68ff66263a43) |

## Choose a host for your PC

Install one of the recommended hosts on your PC and run AriaNX on your Switch.

- **Tested by our team** — [Sunshine](https://github.com/LizardByte/Sunshine), [Apollo](https://github.com/ClassicOldSong/Apollo), [Rubylight](https://github.com/RamazanKara/Rubylight) and [Foundation-Sunshine](https://github.com/AlkaidLab/foundation-sunshine).
- **Also recommended** — [Vibepollo](https://github.com/Nonary/Vibepollo) for its HDR support. We haven’t tested it with this client.

## About the project

**AI-assisted development.** AriaNX is our hobby project. Although we have some brief experience with C++, hardware and graphics programming, the majority of development and porting work in this project was AI-assisted.

We welcome [bug reports](https://github.com/9SpeedRoll/AriaNX/issues), compatibility reports, documentation improvements and code contributions. See the [contribution guide](CONTRIBUTING.md) for what to include.

## Install and pair

1. Use **AriaNX.nro** from your test package or [build it from source](#build-the-rust-client). If the package includes `SHA256SUMS`, compare the NRO hash with the listed value. Back up the previous NRO and settings before upgrading.
2. Copy the file to `sdmc:/switch/AriaNX/AriaNX.nro`. Start it in application mode through your homebrew launcher.
3. Start the host on the PC. For the first connection, put both devices on the same network and use **Add host** to enter the PC's local IPv4 address.
4. Select the host and enter the PIN displayed on the Switch in your host's pairing interface.
5. Open **Applications**, select a game or desktop, and start streaming. If the list is stale, press **Y** to refresh it.

Use the D-pad or stick to move, **A** to select and **B** to go back with default button assignments. Press Left from the list or leftmost app to reach the sidebar. The menu supports touch and uses 720p in handheld mode and 1080p when docked.

**Aria Dark** is the new default. Open **Settings → General → Theme** to preview **Aria Light**, **Pink**, **Switch Light** or **Switch Dark**. Press **+** to save. Upgrading keeps your saved theme, including Borealis Grey under its new name, Switch Light.

For live graphs and benchmarks, enable **Settings → Video & Performance → Performance overlay → Show Performance tab** and press **+** to save. During a stream, open the stream menu and select **Performance**. The tab is off by default and works with Developer Options off.

In the same settings section, turn on **Show FPS and latency** to see the transport round trip and host processing time separately. Choose **FPS position** to move the badge.

**Developer Options** starts hidden. Enable it under **Settings → General**, press **+** to save and reopen Settings. Some of these options can cause hitches. See [which ones to leave off](rust/docs/developer-options.md). Aria Link and Mesh Network remain available in the sidebar.

## Choose a stream profile

Start with **720p, 60 FPS, H.264 and 8 Mbps**. Test during active gameplay. A quiet desktop can use substantially less bandwidth than the configured limit.

We’ve extensively tested **H.264 and H.265 (HEVC)** on the Rust port for Nintendo Switch.

**AV1** will likely work because it follows a similar software decoding path to the original C++ version, but we haven’t tested playback on the Rust port yet.

**RCAS sharpening** starts off for new installations and profiles. Existing settings and FSR presets keep their choices. Change sharpening under **Video**.

**On Switch Wi-Fi, aim for around 10 Mbps.** AriaNX supports higher bitrates, but the Switch's built-in Wi-Fi can struggle with bursts of video traffic. For higher bitrates, use a USB Ethernet adapter and raise the bitrate gradually.

- Use **Balanced** for general play. Try **Low Latency** for faster input response or **Smooth** for steadier movement.
- Use **Settings → Video & Performance → Performance profile** for network presets. Some options depend on a matching external NX module. Use **Custom** to adjust individual controls.
- **Compare all 4 modes** in the Performance tab benchmarks the pacing presets. Private builds with `ARTEMIS_PRIVATE_TESTS=1` also offer **Combination Test** on a paired host. Press **B** to stop it. The host application can stay open.
- Host extensions depend on the PC software and permissions. HDR support is specific to Vibepollo. Start with SDR when troubleshooting.

## Use a controller or a docked mouse

In **Settings → Controls & Input → Controller type**, choose how the host sees your controller. **Xbox** is the default. Choose **PlayStation** and enable motion forwarding for gyro controls in compatible games. Named profiles have their own controller setting. Start a new stream after changing it.

For a docked thin client, open the host's desktop and use a USB keyboard and mouse. To read movement and buttons directly from a USB mouse, enable [**Raw USB mouse**](rust/docs/raw-usb-mouse.md) under **Controls & Input**, save, then unplug and reconnect the mouse. The option starts off.

## Choose frame pacing

Start with **Balanced** for general play. For fast games, try **Low Latency**. **Extreme** shows the newest frames sooner but can make camera movement look uneven. **Smooth** holds more frames in reserve for steadier motion.

See [how the four modes compared on 4G](rust/docs/notes/pacing-on-4g.md) and how to replay your own timing data.

In a 720p60 Switch test, Low Latency averaged **6.26 ms** of client delay with **10 hitches**. Balanced averaged **23.54 ms** with **7 hitches**. A separate simulated replay showed why the scene matters. The revised scheduler cut hitches in one scene and increased them in another.

## Connect away from home

**Untested on Switch.** Our team hasn’t tested the built-in NetBird or WireGuard connections. These are separate from external NX sysmodules. If you try either built-in option, please [share your results](CONTRIBUTING.md#report-a-bug-or-compatibility-result).

Open **Mesh Network → Set Up Connection** and choose **NetBird**, **Tailscale** or **WireGuard**. For built-in Tailscale, select **Connect to Tailscale**, sign in and choose the intended peer. Direct UDP is preferred. A relay may be used when a direct connection is unavailable.

If an external Tailscale NX or NetBird NX sysmodule already routes your traffic, leave the in-app provider off and use the peer's VPN IPv4 address. Discovery alone does not establish which path carried the video.

## Diagnose a hitch

**Known issue with the Switch HUD.** With **Show FPS** and the comparison banner visible together, a HUD refresh can cause a slightly longer frame interval followed by a shorter one about every 250 ms. Turn off **Show FPS** before starting **Compare all 4 modes** to keep the banner on its own. For regular play, close the Performance page and hide the HUD to check whether the jitter persists.

Save a benchmark during active motion with diagnostic recording off. For troubleshooting, record a separate run using the [logging guide](rust/docs/developer-options.md#when-you-need-a-log). Keep the host, game scene, codec, frame rate, bitrate and network direction fixed when comparing builds.

| Observation | What to check |
| --- | --- |
| Video stops arriving | Check host availability and the active route. Compare with a direct LAN session. |
| Frame loss spikes | Compare RTP sequence gaps with frame drops and recovery counters. A missing packet and a missing frame are different events. |
| Video looks uneven despite low loss | Check frame intervals, queue skips and decode time. Averages can hide occasional long gaps. |

The client stores benchmarks under `sdmc:/switch/AriaNX/benchmarks/`. Diagnostic recordings use `stream_diag.log` and `stream_diag.log.1` in the application folder. Review exported files for device names, addresses and other private information before sharing them.

## How the Switch client works

The custom Rust menus share controls between Settings and stream profiles. Built-in Tailscale can pass media and input through memory, skipping local UDP loopback. During packet bursts, it checks for outgoing input between receive batches. The renderer uses three display images by default, or two with **Use triple buffering** turned off. At 60 fps, automatic redraw can bring the third image back into rotation without skipping a picture.

## Build the Rust client

Run these commands from the repository root in Bash. Install the Switch SDK and media dependencies first. The standard package includes TLS and media playback.

```bash
git submodule update --init --recursive extern/moonlight-common-c
rustup toolchain install nightly-2026-10-26 --profile minimal --component rust-src
bash rust/switch/check-options.sh
bash rust/switch/package.sh
```

For the full provider build:

```bash
git submodule update --init --recursive extern/netbird-switch extern/wg-nx
ARTEMIS_SWITCH_REMOTE=1 ARTEMIS_SWITCH_TAILSCALE=1 bash rust/switch/package.sh
```

Neither command enables USB streaming. The shared USB test ID is reserved for private testing.

For a private Aria Link build of 0.0.1, use the full provider dependencies above and explicitly match the version in `rust/VERSION`. The [Windows companion packaging guide](rust/usb-companion/README.md) uses the same version file.

```bash
ARTEMIS_SWITCH_REMOTE=1 ARTEMIS_SWITCH_TAILSCALE=1 \
ARTEMIS_SWITCH_USB_PROBE=1 ARTEMIS_SWITCH_USB_BULK=1 \
ARTEMIS_SWITCH_USB_PRIVATE_VERSION=0.0.1 bash rust/switch/package.sh
```

All three configurations write `rust/switch/build/AriaNX.nro`. The Rust client owns the menus and streaming lifecycle. The package also compiles native media, protocol and platform code. The older C++ client source is kept for reference and is no longer built by CI.

## Run local checks

```bash
cargo test --locked --manifest-path rust/Cargo.toml --workspace
bash rust/switch/tailscale/prepare.sh
cargo test --locked --manifest-path rust/switch/tailscale/Cargo.toml --release --features live
```

On Windows with Visual Studio x64 C++ build tools, run `pwsh -File rust/switch/tests/enet-pipe.ps1` to test ENet queue pressure and retries.

## Credits and license

[XITRIX/Moonlight-Switch](https://github.com/XITRIX/Moonlight-Switch) is the original Switch client. Antoine Boucher built [Artemis-Switch](https://github.com/antoinebou12/Artemis-Switch) on that foundation, adding Artemis and Apollo features. AriaNX began as a fork of Artemis-Switch.

**9SpeedRoll Team** maintain AriaNX.

Thanks to **[RamazanKara](https://github.com/RamazanKara)** of Rubylight for [reviewing the original C++ client and suggesting streaming optimizations](https://github.com/RamazanKara/Rubylight/issues/32#issuecomment-6209330696). Some of his ideas overlapped with work already underway in our Rust client. We also tested and adopted his recommendation to request one slice per video frame when using hardware decoding.

Thanks to [Moonlight](https://github.com/moonlight-stream) for the streaming ecosystem, [Artemis Classic](https://github.com/ClassicOldSong/moonlight-android) and [Artemide](https://github.com/derflacco/moonlight-android) for client design inspiration, and [Apollo](https://github.com/ClassicOldSong/Apollo), [Vibepollo](https://github.com/Nonary/Vibepollo) and [Sunshine](https://github.com/LizardByte/Sunshine) for compatible hosts.

The host extension uses the phase-lock protocol and timing ideas from [Nightjar](https://github.com/RamazanKara/nightjar) by RamazanKara and the [Rubylight control message specification](https://github.com/RamazanKara/Rubylight/blob/main/docs/control-messages.md). Connection-test measurements and bitrate guidance are adapted from [Nightjar](https://github.com/RamazanKara/Rubylight/tree/09df3ada24c59e27f9145ff9bde4abdbea6f6c7d/client) by RamazanKara and contributors, and the optional bandwidth test uses Rubylight’s paired HTTPS `/bandwidth-probe` protocol (GPL-3.0-only).

AriaNX is distributed under the [GNU General Public License, version 3](LICENSE) (GPL-3.0-only), following Moonlight-Switch. This covers the Rust client too: it was written with reference to the earlier code and is not a clean-room rewrite. Bundled and third-party components keep their own notices and licences.

Built-in Tailscale uses `tsnx-core` from [UnderwaterOverground/tailscale-nx](https://github.com/UnderwaterOverground/tailscale-nx), which builds on [tailscale-rs](https://github.com/tailscale/tailscale-rs); see their [licence notices](rust/switch/tailscale/THIRD_PARTY_LICENSES.txt). Ryan Afrizal wrote the first Tailscale provider for this client.

See also the [full credits](docs/source/credits.md).

# Aria Link for Windows

**These are private test releases.** The Switch uses [1209:0002](https://pid.codes/1209/0002/), a shared USB test ID. Keep the NRO and Windows ZIP inside the test team.

**The portable Windows x64 ZIP is the default Aria Link release.** For AriaNX Alpha 27, use the matching package or keep an existing Alpha 25 or 26 installation. Check the enclosed `VERSION` file. Extract the entire folder and start `aria-link.exe`. Keep `aria-link-usb.exe` and the runtime DLL beside it. The helper starts and stops with Aria Link.

**Linux is untested.** We have not tried Aria Link or a USB stream on Linux, and there is no Linux package.

## Connect the Switch

**Windows sets up the USB driver by itself from Alpha 25.** The first connection on a new PC can take a little longer. Aria Link from Alpha 24 and earlier rejects newer Switch builds with **Check the USB device**. PCs set up earlier with Zadig need no changes.

We recommend a **USB 3 data cable** rated for 5 Gbps or faster and a USB 3 port on your PC. Look for the speed rating on the cable or packaging. Some USB-C charging cables carry only USB 2 data. Early load tests confirmed a SuperSpeed connection on the Switch.

1. Start a GameStream host such as [Rubylight](https://github.com/RamazanKara/Rubylight) or [Apollo](https://github.com/ClassicOldSong/Apollo) on the same PC. Open Aria Link. Check the selected HTTP port under **Streaming host**.
2. Connect a USB-C data cable directly between the PC and an undocked Switch. Attach the cable before selecting **Aria Link** below **Add Host** in the Switch sidebar. In Alpha 19 tests 1 and 2, use **Developer Options → Test USB display link** instead.
3. Wait for **USB link ready** in Aria Link. Select **Connect to PC** on the Switch. A saved PC can reuse its pairing after certificate verification. For a new PC, enter the PIN shown on the Switch in the host's pairing interface.
4. Choose **Connect** in AriaNX, select an app or Desktop and start streaming. Keep Aria Link open. End the stream before choosing **Pause** or disconnecting the cable.

The saved **Aria Link (USB)** address cannot be edited. If the PC changes port or ID, compare the ID suffix and port before removing an obsolete entry. Add a network address to open the PC web page by QR code.

### Check a live connection

Starting with Alpha 19 test 4, the Switch shows the USB connection, companion status and host port together. Select **Details** for transfer counters and the USB state. **Stop USB** closes the link.

Once video starts, the Windows app shows elapsed time, transfer rates and peaks for the last 30 samples. When video stops, the setup screen returns.

The Switch performance overlay identifies an active USB stream. **RTT** measures the control round trip through the USB link and local forwarding. **Host proc avg** measures the average time the host reports spending on frames. They measure different work. **N/A** means that measurement is unavailable.

Direct USB bulk uses WinUSB and the local streaming service. The PC still handles capture and encoding. Pairing and certificate verification stay in AriaNX. The connection does not require a USB network adapter, DHCP or a new IP address. The stock dock's USB accessory ports cannot provide this direct connection. Use the normal Ethernet or Wi-Fi path when docked.

Aria Link checks Rubylight's `port` in `%PROGRAMDATA%\Butterpollo\config\sunshine.conf` and verifies the local host's `/serverinfo` response. If unavailable it tries the standard port `47989`. To use a specific port exclusively, run `.\aria-link.exe --port=48589` with your host's HTTP port. The app retries automatically when no host is available.

### Troubleshooting

- **Waiting for your Switch** — Check that the NRO supports direct USB streaming. Older throughput probes only answer diagnostic packets. Close other USB tools and use **Check now**.
- **Start the streaming host** — Check that its HTTP service responds on this PC's loopback address. Confirm the configured port.
- **Windows is setting up USB** — Windows installs its own WinUSB driver for **AriaNX Bulk Probe** (`1209:0002`) the first time you connect. Device Manager lists it under **Universal Serial Bus devices**, possibly as **ADB Device**. If the message stays for over a minute, unplug the cable, reopen Aria Link on the Switch and reconnect. Close Android Studio, scrcpy or any other ADB tool, because they may open the Switch first. Windows uses the same driver rule for Android debugging. PCs already set up with an earlier version keep working.
- **Check the USB device** — Check that the versions are compatible, connect only one Switch and select **Check now**.
- **Manual driver setup** — Use this only if automatic setup fails. In [Zadig](https://zadig.akeo.ie/), choose **Options → List All Devices** and find **AriaNX Bulk Probe** with USB ID `1209:0002`. Stop Aria Link on the Switch and confirm the entry disappears, then reopen it and confirm it returns. Install WinUSB for that exact device only. Leave all other devices alone. Zadig can close after installation.
- **App won't start** — Re-extract the complete ZIP. Run `Diagnose.cmd` and inspect `%TEMP%\Aria-Link-startup.log`.

### Private first-time setup test

Starting with Alpha 19 test 3, you can install a second copy of the same NRO at exactly `sdmc:/switch/AriaNX-USB-Test/AriaNX-USB-Test.nro`. Launch the copy directly from Sphaira. Before pairing, verify the **Aria Link test profile** notice and the empty host list. This copy uses its own host list and pairing credentials. Leave the normal `AriaNX` folder in place. The separate profile persists between launches. Use the normal NRO for updates.

### Legacy Ethernet experiment

Only use `.\aria-link.exe --ncm` to reproduce CDC-NCM discovery with the old Ethernet probe. It expects the PC adapter at `192.168.247.2/30` and exchanges a UDP offer and acknowledgment with `192.168.247.1:49371`. This mode checks discovery only. Leave off `--ncm` for direct USB streaming.

## Build both Windows packages

For each USB streaming release, build the Switch NRO and both Windows packages from the same source revision. Use Windows x64 with PowerShell 7, stable Rust MSVC, Visual Studio C++ Build Tools with the x64 redistributable, [NSIS 3.13](https://nsis.sourceforge.io/Download/) and a graphical session for the hidden smoke test. From the repository root, run

```powershell
pwsh -File rust/usb-companion/package.ps1
```

The script defaults to `rust/VERSION`. It builds the GPUI app and USB helper in their own Cargo workspaces with `--release --locked`. It packages the helper as `aria-link-usb.exe` alongside the app, app-local Visual C++ runtime, diagnostic launcher, README, licenses, `VERSION` and `SHA256SUMS`. It extracts the finished archive, verifies every file and runs both executables with `--smoke` and a restricted DLL search path. These checks do not use a Switch or verify a live stream.

The same command builds the unsigned installer from that verified ZIP. It checks installation, an upgrade with a locked helper, a normal upgrade, both executables and uninstallation in an isolated folder. Only after both packages pass does it write the release files to `dist`. For the private test team, include the **portable ZIP** (recommended), **Setup.exe**, and their two `.sha256` files alongside the matching NRO. Keep private `.test.*` packages local.

Setup compilation uses `makensis.exe` from PATH, the standard NSIS installation folder or `dist/aria-installer-tools/nsis-3.13`. Pass `-MakeNSIS C:\Tools\nsis-3.13\makensis.exe` to choose a specific compiler. For a local ZIP without NSIS, use `-PortableOnly`.

For a private NRO built with a version override, pass that exact version. Add `-Offline` when both workspaces' dependencies are cached. Use a new `-OutputDirectory` to preserve an earlier package.

```powershell
pwsh -File rust/usb-companion/package.ps1 -Version 2.0.0-alpha.19.test.1 -Offline -OutputDirectory dist/private
```

Keep the GPUI shader override in `Cargo.toml` so developer builds also run without a copy of the build PC's Cargo registry. The app uses Aria's theme, Figtree fonts and Lucide icons.

Windows builds embed `aria-link.ico` in the executable. The icon uses Aria’s [desktop mark](src/icons.rs) and [theme](src/theme.rs) at ten sizes from 16 to 256 pixels. Keep resource ID 1 in `aria-link.rc` so GPUI loads it for the window and taskbar. The portable smoke test checks the hidden window’s class icon. The ZIP needs no separate icon file.

## Using Windows Setup

The portable ZIP remains the default. For a Start menu shortcut and removal through **Settings → Apps → Installed apps**, run `Aria-Link-<version>-Windows-x64-Setup.exe`. Setup installs for the current account under `%LOCALAPPDATA%\Programs\Aria Link` and launches the app. It does not install a driver. It leaves startup settings and any separate portable copy alone.

Close Aria Link before installing a newer version. Run the new setup to upgrade in place. Add `/S` for silent installation without launching the app. There is no background updater.

To add setup to an earlier release without rebuilding its ZIP, place the original ZIP and checksum in the same directory and run

```powershell
pwsh -File rust/usb-companion/installer.ps1 -Directory dist -Version 2.0.0-alpha.20
```

For this standalone command, put NSIS on PATH or pass `-MakeNSIS`. Building the installer does not publish it.

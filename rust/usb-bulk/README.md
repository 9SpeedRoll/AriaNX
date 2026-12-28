# Aria Link USB diagnostics

For streaming, follow the [Windows setup guide](../usb-companion/README.md). The following tests are for private builds using the shared USB test ID. Keep the companion closed while running the probe.

## Larger and queued transfers

These need a Switch build whose probe supports larger receives, first built privately as 2.0.0-alpha.25.test.1. Older builds time out on the larger sizes. Close Aria Link on the PC and leave its page open on Switch.

From the repository root, build and run the Windows test helper. The packaged helper has a different name.

```powershell
Set-Location rust/usb-fixture
cargo build --release --locked
# 32, 64 or 128 KiB transfers, 10 seconds each, uncapped
./target/release/aria-compare.exe stress 65536 10 0
# 16 KiB with 1, 2 and 4 transfers queued on the PC, 7 seconds each
./target/release/aria-compare.exe queue 7 1 2 4
```

The host asks for a size with `L32K`, `L64K` or `L128` in place of `PING`. Any other message returns the Switch to 16 KiB, which Aria Link always uses.

## Automatic WinUSB driver

The Switch presents interface class `FF/42/01`, the class Android uses for ADB. The `winusb.inf` that ships with Windows matches this class and loads WinUSB, so no driver file, signature or tool is involved. [MSFN forum reports](https://msfn.org/board/topic/180839-looking-for-universal-signed-android-adb-interface-driver/) (dead link) date the rule to Windows 10 1511. We confirmed the rule itself only on one Windows 11 PC. AriaNX does not speak ADB.

**Driver loading confirmed on 27 December 2026.** With Alpha 25 test 3, a laptop that showed Code 28 on test 2 loaded the Windows driver without Zadig. With the matching Aria Link the user then confirmed that the USB data test works there. The laptop has no streaming host, so a stream through it is not yet recorded. A PC already set up with Zadig also works with Alpha 25 and keeps its existing driver. When testing another PC, use one that never had this device set up with Zadig, because an existing binding hides a failure.

- Windows may name the driver **ADB Device**. The product name stays **AriaNX Bulk Probe**.
- A running ADB server, such as one started by Android Studio or scrcpy, may open the device first. Run `adb kill-server` before using Aria Link.
- Aria Link from Alpha 25 test 3 accepts the old and new class. Older versions reject the new one.

### What did not work

Alpha 25 test 2 advertised [Microsoft OS 2.0 descriptors](https://learn.microsoft.com/en-us/windows-hardware/drivers/usbcon/microsoft-os-2-0-descriptors-specification). On a laptop without an existing driver, Windows reported Code 28 and the Switch recorded no setup request at all. This does not show whether Windows never asked or usb:ds dropped the request. [nxdumptool's guide](https://github.com/DarkMatterCore/nxdumptool/blob/rewrite/host/README.md) also says homebrew cannot provide these descriptors.

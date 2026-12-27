# Aria Link USB diagnostics

For streaming, follow the [Windows setup guide](../usb-companion/README.md). The following tests are for private builds using the shared USB test ID. Keep the companion closed while running the probe.

## Larger and queued transfers

These need a Switch build whose probe supports larger receives, first built privately as 2.0.0-alpha.25.test.1. Older builds time out on the larger sizes. Close Aria Link on the PC and leave its page open on Switch.

```powershell
# 32, 64 or 128 KiB transfers, 10 seconds each, uncapped
./target/release/aria-compare.exe stress 65536 10 0
# 16 KiB with 1, 2 and 4 transfers queued on the PC, 7 seconds each
./target/release/aria-compare.exe queue 7 1 2 4
```

The host asks for a size with `L32K`, `L64K` or `L128` in place of `PING`. Any other message returns the Switch to 16 KiB, which Aria Link always uses.

## Windows release plan

Windows includes WinUSB. Prefer [automatic binding through Microsoft OS descriptors](https://learn.microsoft.com/en-us/windows-hardware/drivers/usbcon/automatic-installation-of-winusb) with the WINUSB compatible ID and a stable device interface GUID. Test 15 lacks these descriptors. Verify that Horizon usb:ds can serve the required control requests, then test on a clean PC with no existing Zadig binding and a production device identity. Confirm discovery, unplug and replug. A previously configured PC cannot prove first-use setup. If descriptor support fails, evaluate a [signed device INF package](https://learn.microsoft.com/en-us/windows-hardware/drivers/usbcon/winusb-installation) referencing the Windows driver. Do not bundle a copied WinUSB binary.

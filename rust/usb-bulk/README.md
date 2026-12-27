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

## Automatic WinUSB driver

The Switch advertises [Microsoft OS 2.0 descriptors](https://learn.microsoft.com/en-us/windows-hardware/drivers/usbcon/microsoft-os-2-0-descriptors-specification) with the `WINUSB` compatible ID and a fixed device interface GUID. Windows 8.1 and later should then bind the driver they already include. The descriptors are in `rust/switch/usb-display/bulk.h` and the reply is in `winusb.inc`.

**Not yet confirmed on hardware.** Windows reads the descriptors with a request to the whole device, and usb:ds only hands requests to interfaces. [nxdumptool's guide](https://github.com/DarkMatterCore/nxdumptool/blob/rewrite/host/README.md) says homebrew cannot provide them. Test on a PC that has never had this device set up with Zadig, because an existing binding hides a failure. Open **Details** on the Switch:

| Details line | Meaning |
|---|---|
| `WinUSB sent 1 of 1`, `Last C041:7` | Windows asked and received the descriptors |
| `WinUSB sent 0 of 1`, `Last C041:7` | The request arrived but the reply failed. Note the error |
| `WinUSB sent 0 of 0` | The request never reached AriaNX, or Windows did not ask. Note the error |

The last request can change after setup. If this route fails, the next option is a [signed INF package](https://learn.microsoft.com/en-us/windows-hardware/drivers/usbcon/winusb-installation) that references the Windows driver. Do not bundle a copied WinUSB binary.

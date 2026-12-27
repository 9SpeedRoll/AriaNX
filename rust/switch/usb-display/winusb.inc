// Answer Windows when it reads the WinUSB descriptors. It is not documented
// whether usb:ds forwards this device-level request to an interface, so the
// counters show on the Switch whether it arrived.
static Result winusb_control(UsbDsInterface *iface) {
    struct usb_control_setup s;
    eventClear(&iface->SetupEvent);
    TRY(usbDsInterface_GetSetupPacket(iface, &s, sizeof s));
    unsigned request = s.bmRequestType * 256u + s.bRequest;
    atomic_store(&setup, request);
    atomic_store(&setup_index, s.wIndex);
    atomic_fetch_add(&setups, 1);
    if (request == (0xc000 | WINUSB_REQUEST) && s.wIndex == WINUSB_INDEX && !s.wValue && s.wLength) {
        size_t n = winusb_descriptors(ctrl);
        TRY(stage(iface, true, n < s.wLength ? n : s.wLength));
        TRY(stage(iface, false, 0));
        atomic_fetch_add(&winusb_sent, 1);
        return 0;
    }
    // The only alternate setting is already active.
    if (request == 0x010b && !s.wValue && !s.wIndex && !s.wLength)
        return stage(iface, true, 0);
    return usbDsInterface_StallCtrl(iface);
}

// Shared EP0 request handler. The Windows replay supplies a simulated
// interface and transport, while probe.c uses the real USB events.
// usb:ds IDsInterface commands follow libnx usbds.c. Match the empty
// status stages in Atmosphere's DsInterface::CtrlDone / CtrlWrite.
// libnx's generic posting helper unconditionally flushes a cache line,
// so do not pass a null address through that helper.
static Result post_status(UsbDsInterface *iface, bool send, u32 *id) {
    if (!iface->initialized)
        return MAKERESULT(Module_Libnx, LibnxError_NotInitialized);
    const struct { u32 size, padding; u64 address; } empty = {0};
    u32 command = (hosversionAtLeast(11, 0, 0) ? 3u : 5u) + (send ? 0u : 1u);
    serviceAssumeDomain(&iface->s);
    return serviceDispatchInOut(&iface->s, command, empty, *id);
}

static Result stage(UsbDsInterface *iface, bool send, size_t n) {
    Event *done = send ? &iface->CtrlInCompletionEvent : &iface->CtrlOutCompletionEvent;
    u32 id, actual;
    eventClear(done);
    if (!n)
        TRY(post_status(iface, send, &id));
    else
        TRY(send ? usbDsInterface_CtrlInPostBufferAsync(iface, ctrl, n, &id)
                 : usbDsInterface_CtrlOutPostBufferAsync(iface, ctrl, n, &id));
    TRY(eventWait(done, 250000000));
    eventClear(done);
    UsbDsReportData reports;
    TRY(send ? usbDsInterface_GetCtrlInReportData(iface, &reports)
             : usbDsInterface_GetCtrlOutReportData(iface, &reports));
    TRY(usbDsParseReportData(&reports, id, NULL, &actual));
    return actual == n ? 0 : BAD_TRANSFER;
}

static Result control(UsbDsInterface *iface) {
    struct usb_control_setup s;
    eventClear(&iface->SetupEvent);
    TRY(usbDsInterface_GetSetupPacket(iface, &s, sizeof s));
    unsigned request = s.bmRequestType * 256u + s.bRequest;
    atomic_store(&setup, request);
    atomic_store(&setup_index, s.wIndex);
    atomic_store(&setup_value, s.wValue);
    if (s.wIndex != iface->interface_index)
        return usbDsInterface_StallCtrl(iface);
    size_t n = 0;
    memset(ctrl, 0, 32);
    if (request == 0x8100 && s.wLength == 2)
        n = 2;
    else if (request == 0x810a && s.wLength == 1) {
        ctrl[0] = iface == data ? alt : 0;
        n = 1;
    } else if (request == 0x010b && !s.wLength && s.wValue <= (iface == data)) {
        Result ack = stage(iface, true, 0);
        if (R_FAILED(ack))
            atomic_fetch_add(&status_failures, 1);
        TRY(ack);
        if (iface == data) {
            alt = (u8)s.wValue;
            announce = alt != 0;
        }
        return 0;
    } else if (iface == comm) {
        switch (request) {
        case 0xa180: // GET_NTB_PARAMETERS
            memcpy(ctrl, parameters, sizeof parameters);
            n = sizeof parameters;
            break;
        case 0xa183:
        case 0xa189:
            n = 2;
            break; // NTB16, no CRC
        case 0xa185:
            memcpy(ctrl, &input_size, 4);
            n = 4;
            break;
        case 0x2186: { // SET_NTB_INPUT_SIZE
            if (s.wLength != 4 || s.wValue)
                break;
            TRY(stage(iface, false, 4));
            u32 requested;
            memcpy(&requested, ctrl, 4);
            if (requested < 2048 || requested > NTB_SIZE)
                break;
            TRY(stage(iface, true, 0));
            input_size = requested;
            atomic_store(&negotiated, 2);
            return 0;
        }
        case 0x2184:
        case 0x218a:
            if (!s.wValue && !s.wLength)
                return stage(iface, true, 0);
            break;
        case 0x2143: // SET_ETHERNET_PACKET_FILTER
            if (s.wLength)
                break;
            TRY(stage(iface, true, 0));
            announce = alt && s.wValue != 0;
            atomic_store(&negotiated, 3);
            return 0;
        }
    }
    if (!n || !s.wLength)
        return usbDsInterface_StallCtrl(iface);
    TRY(stage(iface, true, n < s.wLength ? n : s.wLength));
    TRY(stage(iface, false, 0));
    if (request == 0xa180)
        atomic_store(&negotiated, 1);
    return 0;
}

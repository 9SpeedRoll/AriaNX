// EP0 data and status stages, shared by the bulk and Ethernet probes.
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

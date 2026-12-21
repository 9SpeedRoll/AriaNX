// Optional nbx:ctl v6. Called only from the Rust probe worker.
typedef struct { u32 path, mtu, peak_bytes, drops; } NbxStreamInfo;
_Static_assert(sizeof(NbxStreamInfo) == 16, "nbx:ctl command 7");
bool artemis_nbx_query(u32 ip, bool playing, NbxStreamInfo *info) {
    if (R_FAILED(smInitialize())) return false;
    // Atmosphere HasService avoids waiting on an uninstalled sysmodule.
    SmServiceName name = smEncodeName("nbx:ctl");
    u8 present = 0;
    Service s = {0};
    Result rc = tipcDispatchInOut(smGetServiceSessionTipc(), 65100, name, present);
    if (R_SUCCEEDED(rc) && (present & 1)) rc = smGetService(&s, "nbx:ctl");
    smExit();
    if (R_FAILED(rc) || !serviceIsActive(&s)) return false;
    u32 status[16] = {0};
    rc = serviceDispatchOut(&s, 0, status);
    bool ok = false;
    if (R_SUCCEEDED(rc) && status[0] >= 6) {
        u64 request = ip | ((u64)playing << 32);
        ok = R_SUCCEEDED(serviceDispatchInOut(&s, 7, request, *info)) && info->path;
    }
    serviceClose(&s);
    return ok;
}

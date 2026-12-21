// tailscale-nx native/ctl/tsnx_ctl.h v3. Only called by the network worker.
#include <switch.h>
#include <string.h>

int ariaActivePeers(u8 *out) {
    const SmServiceName name = smEncodeName("tsnx:ctl");
    u8 has = 0;
    // Atmosphere HasService prevents waiting on an absent service.
    if (R_FAILED(tipcDispatchInOut(smGetServiceSessionTipc(), 65100, name, has)) || !(has & 1))
        return -1;
    Service service = {0};
    if (R_FAILED(smGetService(&service, "tsnx:ctl"))) return -1;
    struct { u32 version, state, ip, count, home, flags, rest[10]; } status = {0};
    u32 count = 0;
    Result rc = serviceDispatchOut(&service, 0, status);
    if (R_SUCCEEDED(rc) && status.version >= 3 && (status.flags & 1)) {
        rc = serviceDispatchOut(&service, 5, count,
            .buffer_attrs = { SfBufferAttr_HipcMapAlias | SfBufferAttr_Out },
            .buffers = {{ out, 32 * 40 }});
    } else {
        serviceClose(&service);
        return -1;
    }
    serviceClose(&service);
    return R_SUCCEEDED(rc) && count <= 32 ? (int)count : -1;
}

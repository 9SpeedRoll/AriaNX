// Called only in full application mode, after the applet-mode check.
// Match Borealis switch_wrapper.c. A blocking socket call occupies one
// BSD session, so the streaming workers need room for concurrent requests.
static Result open_stream_sockets(void) {
    SocketInitConfig config = *socketGetDefaultInitConfig();
    config.num_bsd_sessions = 12;
    config.sb_efficiency = 8;
    return socketInitialize(&config);
}

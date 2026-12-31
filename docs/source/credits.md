# Credits

Artemis Switch is a fork. Credit **XITRIX/Moonlight-Switch** first, then Apollo, Artemis Classic, Artemide, and issue/PR inspiration used for Switch-specific UX.

## Upstream and hosts

| Project | Role |
|---|---|
| **[XITRIX/Moonlight-Switch](https://github.com/XITRIX/Moonlight-Switch)** | Upstream Switch client (Borealis UI, Moonlight transport, NVDEC/deko3d). **Primary credit.** |
| [moonlight-stream](https://github.com/moonlight-stream) | Moonlight / GameStream protocol family |
| [Nonary/Vibepollo](https://github.com/Nonary/Vibepollo) | Recommended host in testing (virtual display / HDR) |
| [Nonary/Vibeshine](https://github.com/Nonary/vibeshine) | Sunshine-compatible host with advertised virtual-display launch support |
| [ClassicOldSong/Apollo](https://github.com/ClassicOldSong/Apollo) | Virtual-display host; server commands / clipboard |
| [LizardByte/Sunshine](https://github.com/LizardByte/Sunshine) | Compatibility baseline host |
| [RamazanKara/Rubylight](https://github.com/RamazanKara/Rubylight) | Host phase-lock protocol and paired HTTPS `/bandwidth-probe` protocol (GPL-3.0-only) |
| [Punktfunk](https://punktfunk.unom.io/) | Native-first host with opt-in GameStream compatibility and host-managed virtual displays |

## Remote access

| Project or author | Role |
|---|---|
| Ryan Afrizal | First Tailscale provider for this client, in C++: subnet routers, direct UDP paths and host discovery |
| [UnderwaterOverground/tailscale-nx](https://github.com/UnderwaterOverground/tailscale-nx) | `tsnx-core`, the engine behind built-in Tailscale, patched here (BSD-3-Clause; its TLS driver is GPL-2.0-or-later) |
| [tailscale/tailscale-rs](https://github.com/tailscale/tailscale-rs) | Protocol code used by `tsnx-core` (BSD-3-Clause) |
| [jmpangilinan/netbird-switch](https://github.com/jmpangilinan/netbird-switch) | NetBird support |
| [jmpangilinan/wg-nx](https://github.com/jmpangilinan/wg-nx) | WireGuard support |

Licence notices for the Tailscale engine are in [THIRD_PARTY_LICENSES.txt](../../rust/switch/tailscale/THIRD_PARTY_LICENSES.txt).

## Clients and UX inspiration

| Project | Inspiration |
|---|---|
| [derflacco/moonlight-android](https://github.com/derflacco/moonlight-android) (Artemide) | FSR Performance / Balanced / Quality presets; low-latency client UX |
| [ClassicOldSong/moonlight-android](https://github.com/ClassicOldSong/moonlight-android) (Artemis / Noir) | Apollo companion UX |
| [qiin2333/moonlight-vplus](https://github.com/qiin2333/moonlight-vplus) | Android fork ideas (not all ported) |
| [RamazanKara/Nightjar](https://github.com/RamazanKara/Rubylight/tree/09df3ada24c59e27f9145ff9bde4abdbea6f6c7d/client) | Display phase-lock semantics, pre-stream connection test (latency, jitter, failure rate) and bitrate guidance (GPL-3.0-only) |

## Overlay feature credits

| Overlay area | Credit |
|---|---|
| Quick | Moonlight-Switch overlay base; Apollo for server commands; this fork for focused Quick layout |
| Options | Moonlight-Switch Options; [#323](https://github.com/XITRIX/Moonlight-Switch/issues/323) [@nyanpasu64](https://github.com/nyanpasu64) for pacing inspiration; Artemide for FSR preset naming |
| Performance | Moonlight-Switch stats base; this fork for pipeline / bitrate / benchmark export |

## Issue and PR inspiration

| Link | Author | Used for |
|---|---|---|
| [Moonlight-Switch #323](https://github.com/XITRIX/Moonlight-Switch/issues/323) | [@nyanpasu64](https://github.com/nyanpasu64) | Low-latency frame pacing (opt-in adaptive deadline + latest-frame-wins) |

Upstream Moonlight-Switch is **read-only** for this fork. All shipping work stays in [9SpeedRoll/AriaNX](https://github.com/9SpeedRoll/AriaNX).

## License

See the repository [LICENSE](https://github.com/9SpeedRoll/AriaNX/blob/main/LICENSE). NRO / app author metadata: **9SpeedRoll**.

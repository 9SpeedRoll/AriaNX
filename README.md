# AriaNX-Rust for Nintendo Switch

Stream games and desktop applications from a PC to your Switch. AriaNX-Rust is the **client**. The PC runs a compatible **host** such as [Vibepollo](https://github.com/Nonary/Vibepollo), [Apollo](https://github.com/ClassicOldSong/Apollo) or [Sunshine](https://github.com/LizardByte/Sunshine).

[Download a prerelease](https://github.com/9SpeedRoll/AriaNX/releases)

## Install and pair

1. From the release page, download **AriaNX-Rust.nro**. For an upgrade, keep a backup of your previous NRO and leave your settings and profiles in place.
2. Copy the file to `sdmc:/switch/AriaNX-Rust/AriaNX-Rust.nro`. Start it in application mode through your homebrew launcher.
3. Start the host on the PC. For the first connection, put both devices on the same network and use **Add host** to enter the PC's local IPv4 address.
4. Select the host and enter the PIN displayed on the Switch in your host's pairing interface.
5. Open **Applications**, select a game or desktop, and start streaming. If the list is stale, press **Y** to refresh it.

Use the D-pad or stick to move, **A** to select and **B** to go back with default button assignments. Press Left from the list or leftmost app to reach the sidebar. The menu supports touch and uses 720p in handheld mode and 1080p when docked.

## Choose a stream profile

Start with **720p, 60 FPS, H.264 and 8 Mbps**. Try 15 Mbps during active gameplay if the first session is smooth. Change one setting at a time. A quiet desktop can use substantially less bandwidth than the configured limit.

- Use **Balanced** for general play. Try **Low Latency** for faster input response or **Smooth** for steadier movement.
- Use **Settings → Performance → Performance profile** for network presets. Some options depend on a matching external NX module. Use **Custom** to adjust individual controls.
- On a paired host, **Combination Test** compares pacing and buffering choices across short sessions. It can leave the host application running. Press **B** to stop.
- Host extensions depend on the PC software and permissions. HDR support is specific to Vibepollo. Start with SDR when troubleshooting.

## Connect away from home

Alpha 13 includes experimental built-in Tailscale, WireGuard and NetBird support. For built-in Tailscale, select Tailscale in VPN settings, connect and choose the intended peer. A direct path is preferred. A relay may be used when direct UDP is unavailable.

If an external Tailscale NX or NetBird NX sysmodule already routes your traffic, leave the in-app provider off and use the peer's VPN IPv4 address. Discovery alone does not establish which path carried the video.

## Diagnose a hitch

Enable diagnostic recording and save a benchmark during active motion. Keep the host, game scene, codec, frame rate, bitrate and network direction fixed when comparing builds.

| Observation | What to check |
| --- | --- |
| Video stops arriving | Check host availability and the active route. Compare with a direct LAN session. |
| Frame loss spikes | Compare RTP sequence gaps with frame drops and recovery counters. A missing packet and a missing frame are different events. |
| Video looks uneven despite low loss | Check frame intervals, queue skips and decode time. Averages can hide occasional long gaps. |

The client stores benchmarks under `sdmc:/switch/AriaNX-Rust/benchmarks/`. Diagnostic recordings use `stream_diag.log` and `stream_diag.log.1` in the application folder. Review exported files for device names, addresses and other private information before sharing them.

## Build the Rust client

Run these commands from the repository root in Bash. Install the Switch SDK and media dependencies first. The standard package includes TLS and media playback.

```bash
git submodule update --init --recursive extern/moonlight-common-c
rustup toolchain install nightly-2026-10-26 --profile minimal --component rust-src
bash rust/switch/check-options.sh
bash rust/switch/package.sh
```

For the full provider build:

```bash
git submodule update --init --recursive extern/netbird-switch extern/wg-nx
ARTEMIS_SWITCH_REMOTE=1 ARTEMIS_SWITCH_TAILSCALE=1 bash rust/switch/package.sh
```

Both configurations write `rust/switch/build/AriaNX-Rust.nro`. The Rust client owns the menus and streaming lifecycle. The package also compiles native media, protocol and platform code. The older C++ client source is kept for reference and is no longer built by CI.

## Run local checks

```bash
cargo test --locked --manifest-path rust/Cargo.toml --workspace
bash rust/switch/tailscale/prepare.sh
cargo test --locked --manifest-path rust/switch/tailscale/Cargo.toml --release --features live
```

On Windows with Visual Studio x64 C++ build tools, run `pwsh -File rust/switch/tests/enet-pipe.ps1` to test ENet queue pressure and retries.

## Credits and license

[XITRIX/Moonlight-Switch](https://github.com/XITRIX/Moonlight-Switch) is the original Switch client and the foundation of this fork. **9SpeedRoll Team** maintain AriaNX. The NRO author is **9SpeedRoll**.

Thanks to [Moonlight](https://github.com/moonlight-stream) for the streaming ecosystem, [Artemis Classic](https://github.com/ClassicOldSong/moonlight-android) and [Artemide](https://github.com/derflacco/moonlight-android) for client design inspiration, and [Apollo](https://github.com/ClassicOldSong/Apollo), [Vibepollo](https://github.com/Nonary/Vibepollo) and [Sunshine](https://github.com/LizardByte/Sunshine) for compatible hosts.

AriaNX is distributed under the [GNU General Public License, version 3](LICENSE) (GPL-3.0-only), following Moonlight-Switch. This covers the Rust client too: it was written with reference to the earlier code and is not a clean-room rewrite. Bundled and third-party components keep their own notices and licences.

Built-in Tailscale uses `tsnx-core` from [UnderwaterOverground/tailscale-nx](https://github.com/UnderwaterOverground/tailscale-nx), which builds on [tailscale-rs](https://github.com/tailscale/tailscale-rs); see their [licence notices](rust/switch/tailscale/THIRD_PARTY_LICENSES.txt). Ryan Afrizal wrote the first Tailscale provider for this client.

See also the [full credits](docs/source/credits.md).

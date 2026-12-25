# artemis-stream

Run `cargo test --offline` in this directory for the portable API and option checks.
The default build has no Cargo dependencies and needs no native libraries.

## Native build

Enable `native` to expose `Stream` and `launch_query()`. Use Rust 1.79+
and CMake 3.18+ with a C/C++ toolchain. The build expects the fork's
`extern/moonlight-common-c` at `206c79c240c342229555494a8cadda6c11cad479`
with ENet and nanors checked out. Set `ARTEMIS_MOONLIGHT_DIR` to use another
local checkout of that revision. Supply an unpacked Mbed TLS 3.6 source tree
including its framework. The build downloads nothing.

Tested with x64 MSVC 2022, the Visual Studio CMake generator and Mbed TLS
v3.6.5. In PowerShell, with CMake on PATH or `$env:CMAKE` set to cmake.exe, run

```powershell
$env:ARTEMIS_MBEDTLS_DIR = 'C:\deps\mbedtls'
cargo test --offline --features native
```

Only the tests link the C fixture. The native suite checks the audited
`Limelight.h` layouts, two actual RTSP failures on an ephemeral IPv4 loopback
port, and simulated playback, input and teardown. It performs no pairing.

## Integration

1. Append `launch_query()` to the host client's launch or resume request.
   Build `ServerInfo` from the host address, appversion, optional GfeVersion,
   sessionUrl0 and server codec mask. The client video format mask uses different bits.
2. Construct `StreamOptions::new(input_key, input_iv)` with the exact 16-byte
   values used for launch. Override the 720p60 stereo H.264 defaults with
   the negotiated profile. Only enable formats and capabilities your decoder supports.
3. Implement `VideoRenderer` and `AudioRenderer`. Submit receives borrowed
   fragments in wire order. Copy data before queueing it beyond the callback.
   Return `NeedIdr` on decode failure. Opus `None` means packet loss.
   If video setup or audio init fails, roll back partial allocations before
   returning a nonzero code. Moonlight skips cleanup on that renderer.
   Successful setup can receive cleanup without start if a later stage fails.
4. Run the blocking connection and input loop on a dedicated owner thread.
   Queue control events to that thread. Callbacks may run concurrently, even during
   stop. Keep them short and avoid waiting on the owner.

```rust
use artemis_stream::{AudioRenderer, Error, Event, Input, ServerInfo, Stream,
                     StreamOptions, VideoRenderer};
use std::sync::mpsc::{Receiver, Sender};

fn run(info: ServerInfo<'_>, options: StreamOptions,
       video: impl VideoRenderer, audio: impl AudioRenderer,
       events: Sender<Event>, inputs: Receiver<Input>) -> Result<(), Error> {
    let stream = Stream::connect(info, options, video, audio, move |event| {
        let _ = events.send(event);
    })?;
    // The event consumer closes the input channel on termination or user exit.
    for input in inputs {
        stream.send(input)?;
    }
    stream.stop();
    Ok(())
}
```

Only one session can own the process-global C library. Do not run the legacy
C++ session alongside it. Failed starts already unwind in C. Successful starts
stop exactly once via explicit stop or Drop. The staged native code delivers
termination on the reporting worker. Shutdown joins that worker before the
session slot becomes available. Queue notifications without blocking, tag
queued events with your own session ID, and stop on the owner thread.
Horizon uses panic abort, so callbacks must avoid panics.

## Cancellation and input

Create one `Startup::new()` per attempt. Give `startup.interrupt_handle()`
to the UI and use `startup.connect(...)` on the owner thread with the same
arguments as `Stream::connect`. Calling `handle.interrupt()` requests
cancellation only until that attempt completes. A request that wins returns
`Error::Interrupted` from connect. Wait for connect to return before retrying.
Native socket operations may take time to unwind.

- `send(Input::Key { .. })` uses US virtual keys. `RawKey` requests the
  Sunshine non-normalized form. Use `send_text("こんにちは")` for UTF-8.
  Success means the text was queued. On shutdown the staged sender cancels
  unsent text between code points so queued releases can drain. It checks
  for shutdown every 5 ms during the acknowledgement and processing waits.
  This polling interval does not bound an in-progress transport call.
- `MouseMove` is relative. `MousePosition` and `MouseMoveAsPosition` use
  reference dimensions. Both scroll axes use 120 units per click.
- Check `host_features()` for `PEN_TOUCH_EVENTS` and `CONTROLLER_TOUCH_EVENTS`.
  Use stable pointer IDs and normalized coordinates for touch and pen.
  Fall back to mouse events on `Error::Input(UNSUPPORTED)`.
- Send `ControllerArrival` before controller state and battery reports.
  Use Limelight LI_CTYPE_*, LI_CCAP_* and LI_BATTERY_STATE_* values.
  Clear the departing slot's mask bit in a neutral controller event.
  Honor `Event::MotionRate` including zero to stop reporting.
- `send_server_command(index)` takes an advertised zero-based Apollo index.
  Keep keyboard shortcuts separate. Desktop builds detect the fork patch
  in Limelight.h. Without it the method returns `Error::Input(UNSUPPORTED)`.

## Switch SDK

1. During SDK preparation, generate the Rust-specific translation units from
   the pinned Moonlight source. The script checks the header and C sources
   even for source archives without Git metadata. Both stock and fork Apollo
   headers are accepted. Run from this crate with absolute paths.

   ```sh
   cmake -DML_SOURCE="$ML_SOURCE" -DSTAGE_DIR="$SDK_BUILD/stage" -P native/stage.cmake
   ```

2. In the prebuilt Moonlight archive, compile `ArtemisConnection.c`,
   `ArtemisInputStream.c`, `ArtemisControlStream.c` and `RtspConnection.c` from `$SDK_BUILD/stage` in place
   of `src/Connection.c`, `src/InputStream.c`, `src/ControlStream.c` and `src/RtspConnection.c` with the
   same flags and `$ML_SOURCE/src` include path. Both connection files use the
   URL authority to keep colons in RTSP paths and queries out of the port and
   Host header. `ArtemisConnection.c` exports `ArtemisStartConnection` so linking
   against an archive with the detached termination thread fails. Use this
   archive exclusively for the Rust client. Keep the fork's optional Apollo
   server command patch consistent across headers and sources.
3. Build with the SDK's nightly toolchain and matching Horizon standard library.
   Set `ARTEMIS_APOLLO_COMMANDS=1` only if the archive exports `LiSendExecServerCmd`.

   ```sh
   cargo build --release --features native -Zjson-target-spec \
     --target "$SWITCH_DIR/aarch64-nintendo-switch-newlib.json"
   ```

4. When `target_os = "horizon"`, Cargo skips CMake and all native link directives.
   The integration toolchain supplies the staged Moonlight archive, ENet,
   crypto and platform libraries at final link. The crate's host test fixture
   is excluded. The Rust archive build alone cannot verify final symbol resolution.

The crate supplies the transport and callback boundary. Host discovery,
pairing, launch, media codecs, device output, and final Switch linking remain
outside this crate. Pull rendering is unsupported.

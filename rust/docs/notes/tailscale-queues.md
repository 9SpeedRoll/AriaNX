# Why we stopped sending video to localhost

Once the Tailscale worker had decrypted a video packet, it used to send it over UDP to localhost, where Moonlight would read it back into the same process.

That let Moonlight use its usual sockets without knowing anything about Tailscale, but on the Switch both the send and the receive went through the system socket service.

## How much time did that take?

In one 720p60 recording, a busy pass through the tunnel worker’s loop took 22 ms on average, including 12.9 ms receiving packets and 6.5 ms forwarding them to localhost.

At 60 fps a new picture arrives every 16.7 ms, so 6.5 ms looks like a sizeable chunk of a frame. The worker handles packets in batches that can straddle frame boundaries, though, so the figure tells us how much work went into forwarding a batch, not how much earlier a picture reached the screen.

## What replaced it

Ryan Afrizal wrote the original C++ Tailscale provider. For the Rust implementation, we borrowed an idea from the C++ NetBird client, which already used a ring buffer.

The tunnel worker now copies each incoming media packet into a [bounded ring buffer](../../switch/tailscale/src/relay/video.rs) and wakes the reader. Unlike the NetBird version, the Rust implementation ties each queue to the port negotiated for the current stream, so a new session can reuse the port without inheriting the old reader.

If the reader falls behind, the type of traffic determines which packet the queue drops.

| Incoming traffic | Queue size | When full |
| --- | --- | --- |
| Video or audio | 256 slots of 2 KiB per queue | Discard the oldest packet to make room for the new one. |
| ENet control | 64 slots of 4 KiB | Refuse the new packet. ENet can retransmit reliable messages. |

RTSP also runs in memory, while HTTP and HTTPS still use loopback. Both carry little traffic, so keeping their socket interface saved us from changing another client.

## We still use UDP

The idea of reading up to 16 datagrams in one call came from [UnderwaterOverground’s Tailscale NX sysmodule](https://github.com/UnderwaterOverground/tailscale-nx/blob/85f01e559a26eb03319f1658a8cd930e047471e2/native/driver/tsnx_driver.c#L386-L437). The sysmodule calls `bsdRecvMMsg` directly, while [AriaNX uses libnx’s `recvmmsg` wrapper](../../switch/tailscale/udp.c). Both return immediately if only one datagram is waiting.

Between batches, the [tunnel worker](../../switch/tailscale/src/transport.rs) checks for outgoing input, so a button press can go out in the middle of a burst of video.

Moving packets into memory also means taking over some of the socket’s work, including delivering the final control message and waking any readers still waiting when the stream disconnects.

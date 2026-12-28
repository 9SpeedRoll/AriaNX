# Why we stopped sending video to localhost

By the time AriaNX had received and decrypted a video packet over Tailscale, the packet was already in the same process as Moonlight. We then sent it over UDP to localhost so Moonlight could receive it again.

There was a good reason to do this initially. Moonlight could use its normal sockets without knowing anything about Tailscale. On the Switch, though, both the local send and receive go through the system socket service.

## How much time did that take?

In one 720p60 recording, a busy iteration of the tunnel worker took 22 ms on average. Receiving packets accounted for 12.9 ms and forwarding them to localhost took another 6.5 ms. For comparison, a new picture arrives every 16.7 ms at 60 fps.

It’s tempting to say we saved 6.5 ms per frame. We didn’t measure that. The worker handles a batch of packets at a time and the batch boundaries don’t line up with video frames. What we could remove was the local forwarding step.

## What replaced it

Ryan Afrizal wrote the original C++ Tailscale provider. We’d already used a ring buffer for NetBird in the C++ client, so we tried the same idea in the Rust Tailscale implementation.

The tunnel worker copies each incoming media packet into a bounded queue and wakes the reader. The queue itself is a ring buffer. An important difference from the NetBird implementation is that we attach the queue to the port negotiated for the current stream. A new session can reuse a port without inheriting the old reader.

What happens if the reader falls behind?

| Incoming traffic | Queue size | When full |
| --- | --- | --- |
| Video or audio | 256 slots of 2 KiB per queue | Discard the oldest packet to make room for the new one. |
| ENet control | 64 slots of 4 KiB | Refuse the new packet. ENet can retransmit reliable messages. |

We also moved RTSP into memory. HTTP and HTTPS still use loopback. They carry little traffic, and keeping the normal socket interface there saved us from having to modify another client.

## We still use UDP

The tunnel still has to receive packets from the network. We use a nonblocking `recvmmsg` call to pick up as many as 16 waiting datagrams at once. If only one is waiting, it returns straight away. We also check for outgoing input between batches so a burst of video doesn’t have to finish before we send a button press.

The downside is that we now have to handle things the socket used to do for us. On disconnect we have to deliver the final control message and wake any readers still waiting for data.

[Ring buffer and overflow handling](../../switch/tailscale/src/relay/video.rs) · [Receive batching](../../switch/tailscale/src/relay/batch.rs) · [Switch UDP code](../../switch/tailscale/udp.c)

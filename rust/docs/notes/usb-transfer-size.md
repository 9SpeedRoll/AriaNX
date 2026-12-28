# Why Aria Link still uses 16 KiB transfers

We managed to get about 930 Mbps over a USB cable between a Windows PC and a Switch. We kept the setting that gave us about 365 Mbps.

For the streams we were testing, 10 to 12.5 Mbps was enough. We were more interested in how soon we could get a reply from the Switch.

## Would queuing more transfers help?

We tried keeping one, two, four and eight 16 KiB transfers outstanding on the PC. Throughput stayed between 364 and 365 Mbps. The average round trip went from about 0.35 ms with one transfer to 2.86 ms with eight.

The Switch was handling one receive and one reply at a time. Queuing more work on the PC just gave each transfer longer to wait.

## What about larger transfers?

We changed the Switch test program to accept up to 128 KiB at a time. We ran each size for ten seconds, first in increasing order and then in reverse, with one transfer outstanding.

| Transfer size | Throughput in the two runs | Mean round trip | 99th percentile round trip |
| --- | ---: | ---: | ---: |
| 16 KiB | 366.5 / 366.0 Mbps | 0.355 / 0.356 ms | 0.454 / 0.451 ms |
| 32 KiB | 563.2 / 560.5 Mbps | 0.462 / 0.464 ms | 0.572 / 0.592 ms |
| 64 KiB | 767.1 / 770.7 Mbps | 0.678 / 0.676 ms | 0.873 / 0.829 ms |
| 128 KiB | 938.8 / 925.1 Mbps | 1.111 / 1.127 ms | 1.523 / 1.582 ms |

The larger transfers spread the overhead of each exchange over more data. They also took longer to complete. In the second 128 KiB run the slowest reply took 22.7 ms.

We used WinUSB and a direct SuperSpeed connection with the streaming app closed on the PC. These figures cover a transfer and a short acknowledgement. They exclude the streaming relay, video decoding and display. We haven’t compared these sizes during gameplay.

For now we’re sticking with 16 KiB. If we ever need substantially more throughput, I’d try 64 KiB in a live stream first.

[Test procedure](../../usb-bulk/README.md#larger-and-queued-transfers) · [Windows queue test](../../usb-fixture/src/queue.rs)

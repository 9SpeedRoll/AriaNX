# Why Aria Link still uses 16 KiB transfers

Aria Link uses 16 KiB USB transfers even though 128 KiB transfers managed about 930 Mbps in testing, more than twice the throughput. At 16 KiB we were already getting about 365 Mbps, plenty for the 10 to 12.5 Mbps streams we were testing, and the Switch could reply in about a third of the time.

## Would queuing more transfers help?

The [Windows queue test](../../usb-fixture/src/queue.rs) kept one, two, four or eight 16 KiB transfers outstanding on the PC. Throughput stayed between 364 and 365 Mbps, while the average round trip climbed from 0.35 ms with one transfer to 2.86 ms with eight.

The Switch handled one receive and one reply at a time, so queuing more work on the PC just gave each transfer longer to wait.

## What about larger transfers?

For the [transfer size test](../../usb-bulk/README.md#larger-and-queued-transfers), we kept one transfer outstanding and changed the Switch test program to accept up to 128 KiB at a time. Each size ran for ten seconds, first in increasing order and then in reverse.

| Transfer size | Throughput in the two runs | Mean round trip | 99th percentile round trip |
| --- | ---: | ---: | ---: |
| 16 KiB | 366.5 / 366.0 Mbps | 0.355 / 0.356 ms | 0.454 / 0.451 ms |
| 32 KiB | 563.2 / 560.5 Mbps | 0.462 / 0.464 ms | 0.572 / 0.592 ms |
| 64 KiB | 767.1 / 770.7 Mbps | 0.678 / 0.676 ms | 0.873 / 0.829 ms |
| 128 KiB | 938.8 / 925.1 Mbps | 1.111 / 1.127 ms | 1.523 / 1.582 ms |

Larger transfers spread the overhead of each exchange over more data, but they also took longer to complete, with the slowest reply in the second 128 KiB run taking 22.7 ms.

These timings cover one WinUSB transfer and a short acknowledgement over a direct SuperSpeed connection. The streaming app was closed on the PC, so the test leaves out the relay, video decoding and display.

If a stream ever needs more bandwidth, I’d try 64 KiB during gameplay first, as the live comparison is still open.

# Windows bulk hardware result, 26 December 2026

Windows initially reported Code 28 for AriaNX Bulk Probe (1209:0002). After the operator installed WinUSB with Zadig, Windows reported WinUSB, OK and CM_PROB_NONE. The test 14 fixture opened interface 0 and verified all 101 32-byte exchanges. The fixture labels the expected build and does not read the installed version.

| First RTT | Warm samples | Warm mean | Warm p99 | Warm max |
| ---: | ---: | ---: | ---: | ---: |
| 0.6305 ms | 100 | 0.334337 ms | 0.8083 ms | 1.4005 ms |

The CSV contains 101 distinct sample IDs. Sample 0 was excluded from the warm statistics. This run does not establish sustained streaming performance, reconnect stability or the cause of every Windows warning.

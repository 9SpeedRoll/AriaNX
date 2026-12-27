# Developer Options

**For normal play, and for any latency or smoothness test, leave all of these off.** Several do extra work during a stream and can add hitches.

To show the page, turn on **Settings → General → Developer Options**, press **+** to save, then reopen Settings.

## Which options can cause hitches

| Option | Where | Risk | What it does during a stream |
|---|---|---|---|
| **Render trace** | Developer Options | **Highest** | Writes to the SD card several times per frame, on the thread that draws the picture. Use it only to investigate a crash or a rendering fault. |
| **Record Diagnostic Logs** | Developer Options → Logs | **High** | Writes a status line to the SD card twice a second, plus a larger group once a second. Also turns on extra packet timing. |
| **Show debugging view** | Developer Options | Some | Draws a log panel over the stream and redraws it when its numbers change. **Show logs** in the stream menu is the same setting. |
| **Debug info** | Stream menu | Some | Draws a statistics panel and redraws it when its numbers change. |
| **Show host web config** | Developer Options | None expected | Only adds a row to the host page. |

**Test USB display link**, **Review Diagnostic Logs** and **Clear Diagnostic Logs** are actions you run from Settings. Do not run them while judging a stream.

## What each option is for

| Option | Use it for | Still needed? |
|---|---|---|
| **Render trace** | Recording the exact order of renderer steps before a crash. Added on 2026-12-21 for the alpha.2 memory crashes. | **Not for normal use.** The cause is known and alpha.3 stopped those crashes. The FFmpeg bug behind them is still present but not triggered, so the trace is only useful if a similar crash returns. |
| **Record Diagnostic Logs** | Dropped streams, network loss, slow decoding, and counts such as `imageRedraws=`. It covers the whole session, including the start of a stream, which a manual benchmark misses. | Yes, for a specific problem |
| **Show debugging view** / **Show logs** | Reading recent status on the Switch without copying files | Occasionally |
| **Debug info** | Checking codec, frame rate, bitrate and timing on screen | Yes, for quick checks |
| **Show host web config** | Reaching the host's web settings page from the host page | Yes, if you use it |
| **Test USB display link** | Checking the USB connection to the PC, apart from a stream | Yes, for Aria Link problems |
| **Review / Clear Diagnostic Logs** | Checking saved logs before sharing them, or deleting them | Yes, with the logs |

If the Switch crashes with Render trace on, copy `sdmc:/Artemis-render-trace.log` **before reopening AriaNX**. The next launch with the trace on overwrites it. Keep the matching Atmosphère crash report too.

## What we measured

Only Record Diagnostic Logs has hardware evidence. In one Alpha 24 Wi-Fi run with it on, 12 of 14 gaps over 25 ms in Low Latency came 26–37 ms after the once-a-second log update. An earlier run without logging showed no such rhythm. This is a strong correlation, not proof. A matching run with logging off is still needed.

The other ratings come from reading the code. Nobody has measured their cost on a Switch yet.

## When you need a log

1. Turn on **Record Diagnostic Logs** before starting the stream. Leave the other options off.
2. Reproduce the problem, then exit the stream.
3. Turn it off again.

Do not compare hitch counts from a logged run with an unlogged one. Benchmarks save their own timing data and do not need the log. Logs are saved as `stream_diag.log` and `stream_diag.log.1` in `sdmc:/switch/AriaNX/`. Render trace writes `sdmc:/Artemis-render-trace.log`.

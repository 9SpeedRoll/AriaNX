# Developer Options

**For normal play, and for any latency or smoothness test, leave all of these off.** Several do extra work during a stream and can add hitches.

To show the page, turn on **Settings → General → Developer Options**, press **+** to save, then reopen Settings.

## Which options can cause hitches

| Option | Where | Risk | What it does during a stream |
|---|---|---|---|
| **Record Diagnostic Logs** | Developer Options → Logs | **High** | Up to Alpha 24, writes a status line to the SD card twice a second, plus a larger group once a second. From Alpha 25, writes [in batches](#log-batching). Also turns on extra packet timing. |
| **Show debugging view** | Developer Options | Some | Draws a log panel over the stream and redraws it when its numbers change. **Show logs** in the stream menu is the same setting. |
| **Debug info** | Stream menu | Some | Draws a statistics panel and redraws it when its numbers change. |
| **Show host web config** | Developer Options | None expected | Only adds a row to the host page. |

**Test USB display link**, **Review Diagnostic Logs** and **Clear Diagnostic Logs** are actions you run from Settings. Do not run them while judging a stream.

## What each option is for

| Option | Use it for | Still needed? |
|---|---|---|
| **Record Diagnostic Logs** | Dropped streams, network loss, slow decoding, and counts such as `imageRedraws=`. It covers the whole session, including the start of a stream, which a manual benchmark misses. | Yes, for a specific problem |
| **Show debugging view** / **Show logs** | Reading recent status on the Switch without copying files | Occasionally |
| **Debug info** | Checking codec, frame rate, bitrate and timing on screen | Yes, for quick checks |
| **Show host web config** | Reaching the host's web settings page from the host page | Yes, if you use it |
| **Test USB display link** | Checking the USB connection to the PC, apart from a stream | Yes, for Aria Link problems |
| **Review / Clear Diagnostic Logs** | Checking saved logs before sharing them, or deleting them | Yes, with the logs |

## Render trace

**In Alpha 24 and earlier, leave Render trace off.** It has the highest hitch risk of any option here: it writes to the SD card several times per picture, on the thread that draws. From Alpha 25 the menu option is gone, the old saved choice is ignored and standard builds omit the trace code.

It records the order of the steps that own GPU and decoder memory, with a timestamp for each:

- Opening and closing the renderer, including each block it frees
- Importing each decoded picture, and whether an existing import was reused
- Releasing old imports and picture pools
- Opening, flushing and closing the decoder, and stream resets
- Failures along the way

It does not measure latency or record picture content. It was added on 2026-12-21 for the alpha.2 memory crashes. The bundled FFmpeg can corrupt memory when two hardware decoder devices overlap. AriaNX reuses the decoder on compatible resyncs and prevents a second device from opening while the first is in use. Only enable this trace if a similar crash returns.

For that, make a test build with `ARTEMIS_RENDER_TRACE=1`. It traces from launch. After a crash, copy `sdmc:/Artemis-render-trace.log` **before reopening AriaNX**, because the next launch overwrites it. Keep the matching Atmosphère crash report too.

## What we measured

Only Record Diagnostic Logs has hardware evidence. In one Alpha 24 Wi-Fi run with it on, 12 of 14 gaps over 25 ms in Low Latency came 26–37 ms after the once-a-second log update. An earlier run without logging showed no such rhythm. This is a strong correlation, not proof. A matching run with logging off is still needed.

The other ratings come from reading the code. Nobody has measured their cost on a Switch yet.

## Log batching

Log writes have always run on a background thread, so the stream never waits for one. That thread still shares the CPU and the SD card service with the stream. Alpha 24 and earlier also open and close the file for every line.

Alpha 25 and later keep routine lines in memory and write them together:

- Every 10 seconds, when the stream ends, or when half of the 256 slots are full
- At once for warnings and errors, or when the display loop has been stuck for a second
- Before you review logs, and when you exit the app

A crash can lose up to the last 10 seconds of routine lines. Redaction also moved to the background thread. Building each line and the extra packet timing still run during the stream. **Whether this removes the hitches has not been tested on a Switch.**

## When you need a log

1. Turn on **Record Diagnostic Logs** before starting the stream. Leave the other options off.
2. Reproduce the problem, then exit the stream.
3. Turn it off again.

Do not compare hitch counts from a logged run with an unlogged one. Benchmarks save their own timing data and do not need the log. Logs are saved as `stream_diag.log` and `stream_diag.log.1` in `sdmc:/switch/AriaNX/`.

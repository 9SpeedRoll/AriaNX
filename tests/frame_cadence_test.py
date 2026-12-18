"""Run both production queue paths with fake AVFrame storage and a 60 Hz clock."""
import subprocess
import tempfile
from pathlib import Path

src = Path(__file__).resolve().parents[1] / "app/src/streaming"
header = (src / "AVFrameHolder.hpp").read_text(encoding="utf-8").split("class AVFrameHolder :")[0]
header = header[:header.index('extern "C"')] + header[header.index("struct TimedFrame"):]
header = "\n".join(line for line in header.splitlines()
                   if not line.startswith(('#include "', '#pragma')))
body = (src / "AVFrameHolder.cpp").read_text(encoding="utf-8").split('#include "LowLatencyFrameSelection.hpp"')[1]
fixture = r'''
#include <cstdint>
#include <iostream>
#include "LowLatencyFrameSelection.hpp"
struct AVFrame { int id; };
AVFrame* av_frame_alloc() {return new AVFrame{};}
void av_frame_free(AVFrame** p) {delete *p; *p=nullptr;}
void av_frame_unref(AVFrame*) {}
int av_frame_ref(AVFrame* a, AVFrame* b) {*a=*b;return 0;}
std::chrono::steady_clock::time_point tick;
namespace artemis::streaming {
struct FramePipelineTelemetry {
    static auto instance(){return FramePipelineTelemetry{};}
    bool consumePendingDecodeTiming(auto&,auto&) {return false;}
    void noteFrameSelected(auto,auto,auto){}
};
}
'''
test = r'''
#include <algorithm>
#include <vector>

struct Event { int64_t ns; bool is_pop; int id; };

int main() {
    int failures = 0;
    for (int jitter : {0,1,2})
    for (bool low : {false,true}) for (int fps : {30,60}) {
        AVFrameQueue q;
        q.configure(3, fps, true, low);
        int presented = 0, last = -1, irregular = 0;
        for (int n = 0; n < 630; n++) {
            tick = {};
            tick += std::chrono::nanoseconds(1000000000LL*n/60);
            const auto start = tick;
            const bool late = jitter == 1 && (n / (60/fps)) % 3 == 1;
            auto push = [&] {
                auto frame = q.acquireWriteFrame();
                frame->id = n;
                q.pushTransferred(frame);
            };
            if (n % (60/fps) == 0 && !late) {
                if (jitter < 2) push();
                else if ((n / (60/fps)) % 2) { push(); push(); }
            }
            tick += std::chrono::milliseconds(2);
            bool consumed = false;
            q.pop(&consumed);
            if (n % (60/fps) == 0 && late) {
                tick = start + std::chrono::milliseconds(4);
                push();
            }
            if (n >= 30 && consumed) {
                if (last >= 0 && n-last != 60/fps) irregular++;
                last = n;
                presented++;
            }
        }
        std::cout << "jitter=" << jitter << " low=" << low << " fps=" << fps << " presented=" << presented
                  << " irregular=" << irregular << " dropped=" << q.getFramesDropStat() << std::endl;
        failures += (presented < 10*fps-1 || irregular > 2 || q.getFramesDropStat() > 1);
    }

    // Harsh jitter regimes:
    // 3 = heavy Wi-Fi jitter (0-30ms random per-frame arrival delay)
    // 4 = extreme jitter (0-100ms random per-frame arrival delay + bursts)
    // 5 = 59.94 fps source on 60.00 Hz display with 0-12ms jitter
    // 6 = 3-second freeze mid-stream followed by steady recovery
    // 7 = mobile-data 200ms random jitter
    // 8 = mobile-data 500ms spikes + burst dump every ~2s
    // 9 = mobile-data 2000ms stall + burst dump mid-stream
    for (int jitter : {3, 4, 5, 6, 7, 8, 9})
    for (bool low : {false, true})
    for (int fps : {30, 60}) {
        AVFrameQueue q;
        q.configure(3, fps, true, low);
        std::vector<Event> ev;
        const double srcFps = (jitter == 5) ? (fps * 1000.0 / 1001.0) : static_cast<double>(fps);
        const int totalFrames = static_cast<int>(10.5 * srcFps);
        uint32_t rng = 0x12345678u ^ (jitter * 977u + fps * 13u);
        auto nextRand = [&]() -> uint32_t {
            rng ^= rng << 13; rng ^= rng >> 17; rng ^= rng << 5;
            return rng;
        };
        int64_t lastArrival = 0;
        for (int f = 0; f < totalFrames; f++) {
            int64_t base = static_cast<int64_t>(f * (1e9 / srcFps));
            if (jitter == 6 && f >= 3 * fps && f < 6 * fps) {
                continue; // 3-second network freeze (no frames arrive)
            }
            int64_t delay = 0;
            if (jitter == 3) {
                delay = static_cast<int64_t>(nextRand() % 30000000); // 0..30ms
            } else if (jitter == 4) {
                delay = static_cast<int64_t>(nextRand() % 100000000); // 0..100ms
            } else if (jitter == 5) {
                delay = static_cast<int64_t>(nextRand() % 12000000); // 0..12ms
            } else if (jitter == 7) {
                delay = static_cast<int64_t>(nextRand() % 200000000); // 0..200ms
            } else if (jitter == 8) {
                // Every 2 seconds, hold packets for 500ms then dump them in a burst
                int period = 2 * fps;
                int pos = f % period;
                int holdFrames = fps / 2; // 500ms worth of frames
                if (pos < holdFrames) {
                    delay = static_cast<int64_t>((holdFrames - pos) * (1e9 / srcFps));
                } else {
                    delay = static_cast<int64_t>(nextRand() % 20000000);
                }
            } else if (jitter == 9) {
                // At t=2s, stall for 2000ms and dump all buffered frames at t=4s
                if (f >= 2 * fps && f < 4 * fps) {
                    delay = static_cast<int64_t>((4 * fps - f) * (1e9 / srcFps));
                } else {
                    delay = static_cast<int64_t>(nextRand() % 8000000);
                }
            }
            int64_t arr = std::max(lastArrival + 100000, base + delay); // monotonic (network order)
            lastArrival = arr;
            ev.push_back({arr, false, f});
        }
        for (int n = 0; n < 630; n++) {
            ev.push_back({1000000000LL * n / 60 + 2000000, true, n});
        }
        std::stable_sort(ev.begin(), ev.end(), [](const Event& a, const Event& b) {
            return a.ns < b.ns;
        });

        int presented = 0, lastPop = -1, irregular = 0, postRecoveryIrregular = 0;
        for (const auto& e : ev) {
            tick = std::chrono::steady_clock::time_point{} + std::chrono::nanoseconds(e.ns);
            if (!e.is_pop) {
                auto frame = q.acquireWriteFrame();
                frame->id = e.id;
                q.pushTransferred(frame);
            } else {
                bool consumed = false;
                q.pop(&consumed);
                if (e.id >= 30 && consumed) {
                    if (lastPop >= 0 && e.id - lastPop != 60 / fps) {
                        irregular++;
                        if ((jitter == 6 && e.id >= 400) || (jitter == 9 && e.id >= 300))
                            postRecoveryIrregular++;
                    }
                    lastPop = e.id;
                    presented++;
                }
            }
        }
        std::cout << "jitter=" << jitter << " low=" << low << " fps=" << fps
                  << " presented=" << presented << " irregular=" << irregular
                  << " postRec=" << postRecoveryIrregular
                  << " dropped=" << q.getFramesDropStat()
                  << " empty=" << q.getEmptyQueueStat() << std::endl;
        if (jitter == 6) {
            // After a 3s freeze, recovery must settle cleanly with almost zero post-freeze stutter.
            failures += (presented < 7 * fps - 5 || postRecoveryIrregular > 2);
        } else if (jitter == 9) {
            // After a 2000ms mobile stall + burst dump, must recover cleanly without lingering stutter.
            failures += (presented < 7 * fps || postRecoveryIrregular > 10);
        } else if (jitter == 8) {
            // 500ms stalls every 2s: ~75% of wall time is active, must keep presenting without wedging.
            failures += (presented < 6 * fps);
        } else if (jitter == 7) {
            // 200ms continuous random jitter: must stay alive and keep presenting.
            failures += (presented < (low ? 4 * fps : 5 * fps));
        } else if (jitter == 4) {
            // Even under 100ms random jitter, low-latency (1-frame cap) keeps >= 60% and legacy >= 80%.
            failures += (presented < (low ? 6 * fps : 8 * fps));
        } else {
            failures += (presented < 9 * fps);
        }
    }
    return failures;
}
'''
with tempfile.TemporaryDirectory() as work:
    cpp = Path(work) / "cadence.cpp"
    exe = Path(work) / "cadence.exe"
    cpp.write_text(fixture + header + body.replace("std::chrono::steady_clock::now()", "tick") + test, encoding="utf-8")
    subprocess.run(["g++", "-std=c++20", "-I", str(src), "-I", str(src.parents[2] / "extern/moonlight-common-c/src"), str(cpp), "-o", str(exe)], check=True)
    subprocess.run([str(exe)], check=True)

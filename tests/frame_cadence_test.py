"""Run both production queue paths with fake AVFrame storage and a 60 Hz clock."""
import subprocess
import tempfile
from pathlib import Path

src = Path(__file__).resolve().parents[1] / "app/src/streaming"
header = (src / "AVFrameHolder.hpp").read_text().split("class AVFrameHolder :")[0]
header = header[:header.index('extern "C"')] + header[header.index("struct TimedFrame"):]
header = "\n".join(line for line in header.splitlines()
                   if not line.startswith(('#include "', '#pragma')))
body = (src / "AVFrameHolder.cpp").read_text().split('#include "LowLatencyFrameSelection.hpp"')[1]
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
    void noteFrameQueued(auto){}
    void noteFrameSelected(auto,auto,auto){}
};
}
'''
test = r'''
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
    return failures;
}
'''
with tempfile.TemporaryDirectory() as work:
    cpp = Path(work) / "cadence.cpp"
    exe = Path(work) / "cadence.exe"
    cpp.write_text(fixture + header + body.replace("std::chrono::steady_clock::now()", "tick") + test)
    subprocess.run(["g++", "-std=c++20", "-I", str(src), str(cpp), "-o", str(exe)], check=True)
    subprocess.run([str(exe)], check=True)

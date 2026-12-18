#include "DiagnosticQueue.hpp"
#include "FramePipelineTelemetry.hpp"
#include <cassert>
#include <future>
#include <thread>
#include <vector>
#include <iostream>

using namespace artemis::streaming;
using namespace std::chrono_literals;

int main() {
    DiagnosticQueue<unsigned, 32> logs;
    assert(logs.submit(0));
    for (unsigned i = 1; i < 100; ++i) assert(!logs.submit(i));
    unsigned read = 0;
    logs.drain([&](unsigned value) { assert(read++ == value); });
    assert(read == 32 && logs.takeSkipped() == 68);
    std::atomic<unsigned> written{0};
    std::vector<std::thread> producers;
    for (unsigned i = 0; i < 4; ++i) {
        producers.emplace_back([&] {
            for (unsigned j = 0; j < 25000; ++j)
                if (logs.submit(j)) logs.drain([&](unsigned) { ++written; });
        });
    }
    for (auto& thread : producers) thread.join();
    assert(written + logs.takeSkipped() == 100000);
    assert(logs.submit(123));
    logs.drain([](unsigned value) { assert(value == 123); });

    // Simulate a blocked SD writer. Producers must finish before we unblock it.
    std::promise<void> started, resume;
    auto go = resume.get_future();
    assert(logs.submit(0));
    std::thread writer([&] {
        logs.drain([&](unsigned value) {
            if (value == 0) {
                started.set_value();
                go.wait();
            }
        });
    });
    started.get_future().wait();
    for (unsigned i = 1; i <= 100000; ++i) assert(!logs.submit(i));
    assert(logs.takeSkipped() == 99969);
    resume.set_value();
    writer.join();
    assert(logs.submit(456));
    logs.drain([](unsigned value) { assert(value == 456); });

    auto& p = FramePipelineTelemetry::instance();
    p.noteStreamStart();
    auto t = FramePipelineTelemetry::clock::now();
    p.noteFirstPacket(500, 1000, 2000);
    p.noteFirstPacket(500, 4000, 30000);
    p.noteDecodedFrame(t - 8ms, t - 6ms);
    p.noteDecodedFrame(t - 4ms, t - 3ms);
    p.noteFrameSelected(t - 4ms, t - 3ms, t);
    p.noteFramePresented(0.1, 0);
    auto latency = p.snapshot().clientPipelineMs;
    for (int i = 0; i < 60; ++i) p.noteFramePresented(0.1, 0);
    assert(p.snapshot().clientPipelineMs == latency);
    auto c = p.takeCadence();
    assert(c.fresh == 1 && c.repeats == 60);
    assert(c.received.shortGaps == 1 && c.assembled.longGaps == 1);
    assert(c.decoded.shortGaps == 1 && c.assemblyMaxMs == 26);
    assert(p.takeCadence().fresh == 0);
    std::cout << "PASS bounded logging, concurrent producers, cadence and repeat timing\n";
}

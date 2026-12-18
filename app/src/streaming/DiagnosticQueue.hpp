#pragma once

#include <array>
#include <atomic>
#include <utility>

namespace artemis::streaming {
// Many producers, one drain task. A busy or full queue never stalls a
// producer. Only the worker touches the file system.
template <class T, unsigned Capacity>
class DiagnosticQueue {
    static_assert(Capacity && (Capacity & (Capacity - 1)) == 0);
    struct Slot {
        T value{};
        std::atomic<bool> ready{false};
    };
    std::array<Slot, Capacity> slots{};
    std::atomic<unsigned> head{}, tail{}, skipped{};
    std::atomic<bool> active{};

public:
    unsigned takeSkipped() { return skipped.exchange(0); }

    // True means the caller owns scheduling the single worker.
    bool submit(T value) {
        auto index = tail.load();
        if (index - head.load() >= Capacity ||
            !tail.compare_exchange_strong(index, index + 1)) {
            ++skipped;
            return false;
        }
        auto& slot = slots[index % Capacity];
        slot.value = std::move(value);
        slot.ready.store(true);
        return !active.exchange(true);
    }

    template <class Write>
    void drain(Write write) {
        for (;;) {
            auto& slot = slots[head.load() % Capacity];
            if (!slot.ready.load()) {
                active.store(false);
                // Cover a producer publishing between the empty check and
                // relinquishing ownership. A newly scheduled worker wins.
                if (!slot.ready.load() || active.exchange(true)) return;
                continue;
            }
            write(slot.value);
            slot.ready.store(false);
            ++head;
        }
    }
};
}

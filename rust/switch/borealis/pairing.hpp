#pragma once

#include <nanovg/nanovg.h>
#include <cstring>

namespace aria {

// The Rust adapter sends host, localized instruction and (until verification)
// four ASCII digits, separated by blank lines. Never copy the PIN to a label,
// widget description or formatted string that outlives the active dialog.
class PairingText {
    char text[1025]{};
    char* instruction = nullptr;
    char* pin = nullptr;

    // Keep the last row inside its own box. NanoVG supplies UTF-8 boundaries,
    // including for unspaced text and the shared Chinese and Japanese fonts.
    static void lines(NVGcontext* vg, const char* text, float x, float y, float w,
                      float h, int max_rows, int size, int minimum) {
        NVGtextRow rows[4]{};
        int count;
        float step;
        nvgTextAlign(vg, NVG_ALIGN_LEFT | NVG_ALIGN_MIDDLE);
        const float dots = 32;
        for (;;) {
            nvgFontSize(vg, static_cast<float>(size));
            count = nvgTextBreakLines(vg, text, nullptr, w - dots, rows, max_rows + 1);
            step = size * 1.25f;
            if (size <= minimum || (count <= max_rows && count * step <= h)) break;
            size -= 2;
        }
        const bool overflow = count > max_rows;
        if (overflow) count = max_rows;
        float center = y + (h - (count - 1) * step) * 0.5f;
        for (int i = 0; i < count; ++i, center += step) {
            const auto& row = rows[i];
            const bool truncate = overflow && i == count - 1;
            const float extra = truncate ? nvgTextBounds(vg, 0, 0, "...", nullptr, nullptr) : 0;
            float left = x + (w - row.width - extra) * 0.5f;
            nvgText(vg, left, center, row.start, row.end);
            if (truncate) nvgText(vg, left + row.width, center, "...", nullptr);
        }
    }

public:
    static constexpr float width = 640;
    static constexpr float height = 304;

    PairingText() = default;
    PairingText(const PairingText&) = delete;
    PairingText& operator=(const PairingText&) = delete;
    ~PairingText() { clear(); }

    void clear() {
        volatile char* ptr = text;
        for (size_t i = 0; i < sizeof text; ++i) ptr[i] = 0;
        instruction = pin = nullptr;
    }

    bool set(const char* body, size_t count) {
        clear();
        if (!body || !count || count >= sizeof text) return false;
        memcpy(text, body, count);
        char* split = strstr(text, "\n\n");
        if (!split || split == text || !split[2]) {
            clear();
            return false;
        }
        *split = '\0';
        instruction = split + 2;
        if (char* suffix = strstr(instruction, "\n\n")) {
            *suffix = '\0';
            pin = suffix + 2;
            if (!*instruction || strlen(pin) != 4 || strspn(pin, "0123456789") != 4) {
                clear();
                return false;
            }
        }
        return true;
    }

    void draw(NVGcontext* vg, int font, float x, float y, float w, float h) const {
        if (!instruction || w <= 0 || h <= 0) return;
        nvgSave(vg);
        nvgIntersectScissor(vg, x, y, w, h);
        nvgTranslate(vg, x, y);
        nvgScale(vg, w / width, h / height);
        nvgFontFaceId(vg, font);
        nvgFillColor(vg, nvgRGB(0, 0, 0));
        const float top = pin ? 0.0f : 68.0f;
        lines(vg, text, 0, top, width, 56, 1, 42, 24);
        nvgFillColor(vg, nvgRGB(72, 48, 60));
        lines(vg, instruction, 0, top + 56, width, 108, 3, 30, 18);
        if (pin) {
            // Match the Rust fallback's four 96 x 116 cells with 12px gaps.
            nvgTextAlign(vg, NVG_ALIGN_CENTER | NVG_ALIGN_MIDDLE);
            nvgFontSize(vg, 108);
            for (int i = 0; i < 4; ++i) {
                float left = (width - 420) * 0.5f + i * 108;
                nvgBeginPath(vg);
                nvgRect(vg, left, 180, 96, 116);
                nvgFillColor(vg, nvgRGB(255, 255, 255));
                nvgFill(vg);
                nvgBeginPath(vg);
                nvgRect(vg, left, 296, 96, 4);
                nvgFillColor(vg, nvgRGB(244, 152, 188));
                nvgFill(vg);
                nvgFillColor(vg, nvgRGB(0, 0, 0));
                nvgText(vg, left + 48, 238, pin + i, pin + i + 1);
            }
        }
        nvgRestore(vg);
    }
};

} // namespace aria

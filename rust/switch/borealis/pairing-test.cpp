// Host-side test using the fork's real NanoVG line breaking and glyph meshes.
// From rust/switch with an MSVC developer prompt:
// set "NG=..\..\extern\borealis\library"
// cl /nologo /std:c11 /c /DNVG_NO_STB /DNVG_INIT_FONTIMAGE_SIZE=2048 /I"%NG%\include\borealis\extern\nanovg" "%NG%\lib\extern\nanovg\nanovg.c" /Fo"%TEMP%\aria-nvg.obj"
// cl /nologo /std:c++20 /utf-8 /EHsc /W4 /WX /external:I"%NG%\include\borealis\extern" /external:W0 borealis\pairing-test.cpp "%TEMP%\aria-nvg.obj" /Fo"%TEMP%\aria-pair.obj" /Fe"%TEMP%\aria-pair.exe"
// "%TEMP%\aria-pair.exe"
#include "pairing.hpp"
#include <cassert>
#include <string>

namespace {
struct Trace {
    float scale;
    bool has_pin;
    int fills, digits, labels;
};

NVGcontext* renderer(Trace& trace) {
    NVGparams p{};
    p.userPtr = &trace;
    p.renderCreate = [](void*) { return 1; };
    p.renderCreateTexture = [](void*, int, int, int, int, const unsigned char*) { return 1; };
    p.renderUpdateTexture = [](void*, int, int, int, int, int, const unsigned char*) { return 1; };
    p.renderDeleteTexture = [](void*, int) { return 1; };
    p.renderViewport = [](void*, float, float, float) {};
    p.renderFlush = [](void*) {};
    p.renderFill = [](void* ctx, NVGpaint*, NVGcompositeOperationState, NVGscissor*,
                      float, const float*, const NVGpath*, int) {
        ++static_cast<Trace*>(ctx)->fills;
    };
    p.renderTriangles = [](void* ctx, NVGpaint*, NVGcompositeOperationState, NVGscissor*,
                           const NVGvertex* v, int n, float) {
        auto& t = *static_cast<Trace*>(ctx);
        if (n == 0) return;
        const bool digit = t.fills != 0;
        const float left = digit ? 110.0f + t.digits * 108.0f : 0.0f;
        if (digit) assert(n == 6 && t.fills == 2 * (t.digits + 1));
        for (int i = 0; i < n; ++i) {
            float x = v[i].x / t.scale, y = v[i].y / t.scale;
            assert(x >= left && x <= left + (digit ? 96 : 640));
            assert(y >= 0 && y <= 304);
            if (digit) assert(y >= 180 && y <= 296);
            else if (t.has_pin) assert(y < 180);
        }
        if (digit) ++t.digits;
        else ++t.labels;
    };
    return nvgCreateInternal(&p);
}
} // namespace

int main() {
    Trace trace{};
    auto* vg = renderer(trace);
    assert(vg);
    int font = nvgCreateFont(vg, "Switch", "../../resources/font/switch_font.ttf");
    assert(font >= 0);
    aria::PairingText text;
    const std::string host = std::string(253, 'W') + "\n\n";
    for (float scale : {1.0f, 1.5f}) {
        auto draw = [&](int digits, bool labels) {
            trace = {scale, digits != 0, 0, 0, 0};
            nvgBeginFrame(vg, 1280 * scale, 720 * scale, 1);
            nvgScale(vg, scale, scale);
            text.draw(vg, font, 0, 0, 640, 304);
            nvgEndFrame(vg);
            assert(trace.digits == digits && trace.fills == 2 * digits);
            assert((trace.labels > 0) == labels);
        };
        std::string long_cjk;
        for (int i = 0; i < 42; ++i) long_cjk += "配對輸入";
        for (const auto& instruction : {
                 std::string("Pair up Enter PIN on your host device"),
                 std::string("Подключение Введите PIN на вашем хосте"),
                 std::string("ペアリング 入力 PIN ホストデバイス上"),
                 long_cjk,
                 std::string(763, 'W')}) {
            std::string prompt = host + instruction + "\n\n0483";
            assert(text.set(prompt.c_str(), prompt.size()));
            draw(4, true);
            std::string verify = host + "Verifying host certificate...";
            assert(text.set(verify.c_str(), verify.size()));
            draw(0, true);
            assert(text.set(prompt.c_str(), prompt.size()));
            text.clear();
            draw(0, false);
            assert(text.set(prompt.c_str(), prompt.size()));
            prompt.back() = 'x';
            assert(!text.set(prompt.c_str(), prompt.size()));
            draw(0, false);
        }
    }
    nvgDeleteInternal(vg);
}

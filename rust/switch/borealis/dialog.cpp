// A single main-thread Borealis application. Its swapchain exists only while
// Rust holds the menu window. Input, applet events and pairing stay in Rust.
#include <borealis.hpp>
#include <borealis/platforms/switch/switch_video.hpp>
#include <switch.h>
#include <cstring>
#include <memory>

namespace {
using App = brls::Application;
using brls::TransitionAnimation;

bool main_thread() {
    return threadGetCurHandle() == envGetMainThreadHandle();
}

class Background final : public brls::View {
    int image = 0;
    uint32_t w = 0, h = 0;
public:
    Background() {
        // Popping a modal needs a live focus target below it.
        setFocusable(true);
        setHideHighlight(true);
    }

    void release() {
        if (image > 0) nvgDeleteImage(App::getNVGContext(), image);
        image = 0;
    }

    bool upload(const uint8_t* data, uint32_t width, uint32_t height) {
        NVGcontext* vg = App::getNVGContext();
        if (image > 0 && (width != w || height != h)) {
            video()->getQueue().waitIdle();
            release();
        }
        if (image > 0) {
            nvgUpdateImage(vg, image, data);
        } else {
            w = width;
            h = height;
            image = nvgCreateImageRGBA(vg, w, h, NVG_IMAGE_NEAREST, data);
        }
        return image > 0;
    }

    static brls::SwitchVideoContext* video() {
        return static_cast<brls::SwitchVideoContext*>(App::getPlatform()->getVideoContext());
    }

    void draw(NVGcontext* vg, float x, float y, float width, float height,
              brls::Style, brls::FrameContext*) override {
        if (image <= 0) return;
        nvgBeginPath(vg);
        nvgRect(vg, x, y, width, height);
        nvgFillPaint(vg, nvgImagePattern(vg, x, y, width, height, 0, image, 1));
        nvgFill(vg);
    }
};

// Do not put the PIN in a title, log, texture cache or widget description.
// The active dialog owns this copy. Wipe it before deferred view deletion.
class Message final : public brls::View {
    char text[1025]{};
public:
    Message() { setDimensions(640, 230); }
    ~Message() override { clear(); }

    void clear() {
        volatile char* ptr = text;
        for (size_t i = 0; i < sizeof text; ++i) ptr[i] = 0;
    }

    void set(const char* message, size_t count) {
        clear();
        memcpy(text, message, count);
    }

    void draw(NVGcontext* vg, float x, float y, float w, float h,
              brls::Style, brls::FrameContext*) override {
        nvgSave(vg);
        nvgIntersectScissor(vg, x, y, w, h);
        nvgFontFaceId(vg, App::getDefaultFont());
        nvgTextAlign(vg, NVG_ALIGN_CENTER | NVG_ALIGN_TOP);
        nvgTextLineHeight(vg, 1.2f);
        nvgFillColor(vg, nvgRGB(0, 0, 0));
        float bounds[4]{};
        for (int size = 32; size >= 18; size -= 2) {
            nvgFontSize(vg, size);
            nvgTextBoxBounds(vg, 0, 0, w, text, nullptr, bounds);
            if (bounds[3] - bounds[1] <= h) break;
        }
        nvgTextBox(vg, x, y + (h - bounds[3] - bounds[1]) * 0.5f, w, text, nullptr);
        nvgRestore(vg);
    }
};

enum class State { Fresh, Open, Suspended, Finished };
State state = State::Fresh;
bool initialized = false, fonts = false, painted = false;
Background* background = nullptr;
Message* message = nullptr;
brls::View* button = nullptr;
char caption[129]{};

void dismiss() {
    if (!message) return;
    message->clear();
    message = nullptr;
    button = nullptr;
    painted = false;
    App::popActivity(TransitionAnimation::NONE);
}

void finish() noexcept {
    state = State::Finished;
    if (message) message->clear();
    message = nullptr;
    button = nullptr;
    background = nullptr;
    if (initialized) {
        initialized = false;
        try {
            App::quit();
            App::mainLoop(); // quit is handled before input or rendering
        } catch (...) {
            // A partially dismantled font atlas may still reference pl:u.
            return;
        }
    }
    if (fonts) {
        plExit();
        fonts = false;
    }
}

bool draw() {
    if (!App::mainLoop()) {
        initialized = false; // Borealis already destroyed its platform.
        message = nullptr;
        finish();
        return false;
    }
    painted = true;
    return true;
}

bool start() {
    if (R_FAILED(plInitialize(PlServiceType_User))) return false;
    fonts = true;
    PlFontData regular{};
    if (R_FAILED(plGetSharedFontByType(&regular, PlSharedFontType_Standard))) return false;
    // The libnx console has relinquished the window. Do not write to it.
    brls::Logger::setLogLevel(static_cast<brls::LogLevel>(-1));
    if (!App::init()) return false;
    initialized = true;
    auto theme = App::getTheme();
    auto black = nvgRGB(0, 0, 0);
    theme.addColor("brls/background", nvgRGB(255, 209, 226));
    theme.addColor("brls/text", black);
    theme.addColor("brls/backdrop", nvgRGBA(0, 0, 0, 160));
    theme.addColor("brls/accent", black);
    theme.addColor("brls/highlight/background", nvgRGB(255, 228, 238));
    theme.addColor("brls/highlight/color1", black);
    theme.addColor("brls/highlight/color2", nvgRGB(24, 24, 24));
    App::createWindow("AriaNX-Rust");
    if (App::getDefaultFont() < 0) return false;
    background = new Background;
    App::pushActivity(new brls::Activity(background), TransitionAnimation::NONE);
    return true;
}
} // namespace

extern "C" bool aria_brls_open() noexcept {
    if (!main_thread() || state == State::Open || state == State::Finished) return false;
    try {
        if (state == State::Suspended) {
            Background::video()->acquireWindow();
        } else if (!start()) {
            finish();
            return false;
        }
        state = State::Open;
        return true;
    } catch (...) {
        finish();
        return false;
    }
}

extern "C" bool aria_brls_present(const uint8_t* rgba, size_t bytes,
                                  uint32_t w, uint32_t h) noexcept {
    if (!main_thread() || state != State::Open || !rgba ||
        !((w == 1280 && h == 720) || (w == 1920 && h == 1080)) ||
        bytes != w * h * 4) return false;
    try {
        return background->upload(rgba, w, h) && draw();
    } catch (...) {
        finish();
        return false;
    }
}

extern "C" bool aria_brls_tick() noexcept {
    if (!main_thread() || state != State::Open) return false;
    try { return draw(); }
    catch (...) { finish(); return false; }
}

// Pass two NUL-terminated UTF-8 strings, or two null pointers to dismiss.
// No drawing here: the subsequent present/tick composites both layers.
extern "C" bool aria_brls_modal(const char* body, const char* cancel) noexcept {
    if (!main_thread() || state != State::Open) return false;
    try {
        if (!body && !cancel) {
            dismiss();
            return true;
        }
        if (!body || !cancel) return false;
        size_t n = strnlen(body, 1025), len = strnlen(cancel, sizeof caption);
        if (!n || n > 1024 || !len || len >= sizeof caption) return false;
        if (message && strcmp(caption, cancel)) dismiss();
        if (!message) {
            auto box = std::make_unique<brls::Box>();
            box->setAlignItems(brls::AlignItems::CENTER);
            box->setPadding(28);
            auto label = new Message;
            box->addView(label);
            auto dialog = new brls::Dialog(box.release());
            dialog->addButton(cancel, [] {});
            App::pushActivity(new brls::Activity(dialog), TransitionAnimation::NONE);
            message = label;
            button = dialog->getView("brls/dialog/button1");
            memcpy(caption, cancel, len + 1);
            painted = false;
        }
        message->set(body, n);
        return button != nullptr;
    } catch (...) {
        finish();
        return false;
    }
}

// Logical coordinates shared by both dock states. Rust performs cancellation.
extern "C" bool aria_brls_cancel_hit(uint32_t x, uint32_t y) noexcept {
    if (!main_thread() || state != State::Open || !button || !painted ||
        x >= 1280 || y >= 720) return false;
    try {
        auto r = button->getFrame();
        return x >= r.origin.x && y >= r.origin.y &&
               x < r.origin.x + r.size.width && y < r.origin.y + r.size.height;
    } catch (...) { return false; }
}

extern "C" void aria_brls_close() noexcept {
    if (!main_thread() || state != State::Open) return;
    try {
        dismiss();
        // Releasing the swapchain waits for both the image and the atlas.
        Background::video()->releaseWindow();
        background->release();
        state = State::Suspended;
    } catch (...) { finish(); }
}

extern "C" void aria_brls_shutdown() noexcept {
    if (main_thread() && state != State::Finished) finish();
}

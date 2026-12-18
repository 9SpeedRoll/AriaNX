//
//  keyboard_view.cpp
//  Moonlight
//
//  Created by Даниил Виноградов on 14.06.2021.
//

#include "keyboard_view.hpp"
#include <Limelight.h>
#include "streaming/LatencyDiagnostics.hpp"
#include "Settings.hpp"
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
#include "vpn/VpnFileLogger.hpp"
#endif
#include <chrono>
#include <cmath>
#include <libretro-common/retro_timers.h>
#include <algorithm>

using namespace brls;

short KeyboardCodes[_VK_KEY_MAX]
{
    0x08, 0x1B, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37,
    0x38, 0x39, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x52,
    0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x0D, 0x20,
    0xA3, 0xA5, 0xA1, 0x5B, 0xBE, 0xBC, 0x70, 0x71, 0x72, 0x73,
    0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x7B, 0x09, 0x2E,
    0xBA, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE, 0xBD, 0xBB, 0x28,
    0x25, 0x27, 0x26, 0x14,
    0xE2, // VK_OEM_102
    0xA4, // VK_LEFT_ALT
    0xA2, 0xA0, // left Ctrl and left Shift
};

std::chrono::high_resolution_clock::time_point rumbleLastButtonClicked;
bool rumblingActive = false;

bool keysState[_VK_KEY_MAX];
bool keysStateInited = false;
brls::InputManager* inputManager = nullptr;

void logKeyboardDiag(const std::string& msg) {
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    if (Settings::instance().record_diag_logs()) {
        VpnFileLogger::append(Settings::instance().working_dir() + "/stream_diag.log",
                              "Stream", VpnFileLogger::Severity::Info, msg);
    }
#else
    (void)msg;
#endif
}

void startRumbling() {
    rumbleLastButtonClicked = std::chrono::high_resolution_clock::now();
    if (!rumblingActive && inputManager) {
        rumblingActive = true;
        inputManager->sendRumble(0, 20000, 20000);
    }
}

ButtonView::ButtonView(KeyboardView* keyboardView)
    : keyboardView(keyboardView) {
    setFocusable(true);
    setHideHighlightBackground(true);
    setHighlightCornerRadius(11);
    setHideClickAnimation(true);

    registerClickAction([](View* view) { return true; });

    if (inputManager == nullptr)
        inputManager = Application::getPlatform()->getInputManager();

    setBackgroundColor(nvgRGB(60, 60, 60));
    if (keyboardView->extended) {
        // Avoid NVG_STENCIL_STROKES borders and per-key shadows across ~78 keys on deko3d;
        // rely on backdrop/key contrast instead so we stay well inside NanoVG pool limits.
        setBackgroundColor(nvgRGB(255, 224, 236));
    }
    setWidth(90);
    setHeight(keyboardView->extended ? 48 : 56);

    setAlignItems(AlignItems::CENTER);
    setJustifyContent(JustifyContent::CENTER);

    charLabel = new Label();
    charLabel->setHorizontalAlign(HorizontalAlign::CENTER);
    charLabel->setVerticalAlign(VerticalAlign::CENTER);
    charLabel->setTextColor(keyboardView->extended ? nvgRGB(0, 0, 0) : nvgRGB(255, 255, 255));
    charLabel->setFontSize(27);
    addView(charLabel);

    setCornerRadius(8);
    if (!keyboardView->extended) {
        setShadowVisibility(true);
        setShadowType(ShadowType::GENERIC);
    }

    shiftSubscription = KeyboardView::shiftUpdated.subscribe([this] {
        if (!dummy && key < _VK_KEY_MAX) {
            if ((this->getClickAlpha() == 0 && keysState[this->key]) ||
                (this->getClickAlpha() > 0 && !keysState[this->key]))
                this->playClickAnimation(!keysState[this->key], false, true);
        }
        applyTitle();
    });

    registerCallback();
}

ButtonView::~ButtonView() {
    KeyboardView::shiftUpdated.unsubscribe(shiftSubscription);
}

void ButtonView::draw(NVGcontext* vg, float x, float y, float width,
                      float height, brls::Style style,
                      brls::FrameContext* ctx) {
    if (keyboardView->extended && triggerType && !dummy && key < _VK_KEY_MAX)
        setBackgroundColor(keysState[key] ? nvgRGB(255, 106, 164) : nvgRGB(255, 224, 236));
    Box::draw(vg, x, y, width, height, style, ctx);
    if (!focused || !inputManager)
        return;

    static ControllerState oldController;
    ControllerState controller;
    inputManager->updateUnifiedControllerState(&controller);

    auto button = inputManager->mapControllerState(BUTTON_A);
    if (oldController.buttons[button] != controller.buttons[button]) {
        bool pressed = controller.buttons[button];
        if (!triggerType) {
            if (!dummy && key < _VK_KEY_MAX) {
                keysState[key] = pressed;
                this->playClickAnimation(!pressed, false, true);
            }
        } else if (pressed && !dummy && key < _VK_KEY_MAX) {
            keysState[key] = !keysState[key];
            this->playClickAnimation(!keysState[key], false, true);
        }

        if (event != NULL) {
            if (pressed && !focusJustGained) {
                event();
            }
        }
    }

    focusJustGained = false;
    oldController = controller;
}

void ButtonView::onFocusGained() {
    Box::onFocusGained();
    focusJustGained = true;
}

void ButtonView::onFocusLost() {
    Box::onFocusLost();
    if (!triggerType && !dummy && key < _VK_KEY_MAX) {
        keysState[key] = false;
        if (this->getClickAlpha() > 0)
            this->playClickAnimation(true, false, true);
    }
}

const KeyboardLocale& ButtonView::getCurrentLocale() {
    KeyboardView::ensureLocales();
    int selectedLang = keyboardView->keyboardLangLock != -1
                           ? keyboardView->keyboardLangLock
                           : Settings::instance().get_keyboard_locale();
    if (selectedLang < 0 ||
        static_cast<size_t>(selectedLang) >= KeyboardView::getLocales().size()) {
        Settings::instance().set_keyboard_locale(0);
        selectedLang = 0;
    }

    return KeyboardView::getLocales()[static_cast<size_t>(selectedLang)];
}

void ButtonView::applyTitle() {
    if (dummy || key >= _VK_KEY_MAX)
        return;

    if (keyboardView->extended) {
        if (key >= VK_F1 && key <= VK_F12) {
            charLabel->setText("F" + std::to_string(key - VK_F1 + 1));
            return;
        }
        const char* name = nullptr;
        switch (key) {
        case VK_LEFT_CTRL: case VK_RCONTROL: name = "Ctrl"; break;
        case VK_LEFT_SHIFT: case VK_RSHIFT: name = "Shift"; break;
        case VK_LEFT_ALT: name = "Alt"; break;
        case VK_RMENU: name = "AltGr"; break;
        case VK_LWIN: name = "Win"; break;
        case VK_ESCAPE: name = "Esc"; break;
        case VK_DELETE: name = "Del"; break;
        case VK_TAB: name = "Tab"; break;
        case VK_CAPITAL: name = "Caps Lock"; break;
        case VK_BACK: name = "Backspace"; break;
        case VK_RETURN: name = "Enter"; break;
        default: break;
        }
        if (name) {
            charLabel->setText(name);
            return;
        }
    }

    // We need to map only key title, virtual keys are constant (which could be a bug in Sunshine)
    KeyboardKeys mappedKey = key;
    if (key == VK_LEFT_CTRL) mappedKey = VK_RCONTROL;
    if (key == VK_LEFT_SHIFT) mappedKey = VK_RSHIFT;
    const auto& selectedLang = getCurrentLocale();
    if (selectedLang.keyMapper.contains(key)) {
        mappedKey = selectedLang.keyMapper.at(key);
    }

    // AltGr wins over Shift when the layout defines a glyph for it.
    int level = (keysState[VK_RSHIFT] || keysState[VK_LEFT_SHIFT])
        ? KEYBOARD_LABEL_SHIFT : KEYBOARD_LABEL_BASE;
    if (keysState[VK_RMENU] &&
        !selectedLang.localization[mappedKey][KEYBOARD_LABEL_ALTGR].empty())
        level = KEYBOARD_LABEL_ALTGR;

    charLabel->setText(key == VK_LEFT_ALT ? "Alt" : selectedLang.localization[mappedKey][level]);
}

void ButtonView::setKey(KeyboardKeys key) {

    this->dummy = false;
    this->key = key;
    this->applyTitle();

    if (keysState[key])
        this->playClickAnimation(false, false, true);
}

void ButtonView::registerCallback() {
    auto* tapRecognizer =
        new TapGestureRecognizer([this](TapGestureStatus status, Sound* sound) {
            if (!triggerType) {
                this->playClickAnimation(
                    status.state != brls::GestureState::START, false, true);

                switch (status.state) {
                case brls::GestureState::START:
                    startRumbling();

                    if (!dummy && key < _VK_KEY_MAX)
                        keysState[key] = true;
                    break;
                case brls::GestureState::END:
                case brls::GestureState::FAILED:
                    if (!dummy && key < _VK_KEY_MAX)
                        keysState[key] = false;

                    if (status.state == brls::GestureState::END && event != nullptr)
                        event();
                    break;
                default:
                    if (!dummy && key < _VK_KEY_MAX)
                        keysState[key] = false;
                    break;
                }
            } else if (!dummy && key < _VK_KEY_MAX) {
                switch (status.state) {
                case brls::GestureState::START:
                    startRumbling();
                    if (!keysState[key])
                        this->playClickAnimation(false, false, true);
                    break;
                case brls::GestureState::FAILED:
                    if (!keysState[key])
                        this->playClickAnimation(true, false, true);
                    break;
                case brls::GestureState::END:
                    keysState[key] = !keysState[key];
                    if (event != nullptr)
                        event();

                    if (!keysState[key])
                        this->playClickAnimation(!keysState[key], false, true);
                    break;
                default:
                    break;
                }
            }
        });
    tapRecognizer->setForceRecognision(true);
    addGestureRecognizer(tapRecognizer);
}

void KeyboardView::ensureLocales() {
    if (locales.empty()) {
        createLocales();
    }
}

KeyboardView::KeyboardView(bool focusable)
    : Box(Axis::COLUMN), needFocus(focusable) {
    ensureLocales();

    if (!keysStateInited) {
        keysStateInited = true;
        for (int i = 0; i < _VK_KEY_MAX; i++)
            keysState[i] = false;
    }

    setBackgroundColor(nvgRGBA(120, 120, 120, 200));
    setAlignItems(AlignItems::CENTER);
    setPaddingTop(24);
    setPaddingBottom(24);

    const KeyboardType keyboardType = Settings::instance().get_keyboard_type();
    artemis::latency::lastKeyboardType.store(static_cast<int>(keyboardType),
                                             std::memory_order_relaxed);
    logKeyboardDiag("KeyboardView: enter type=" +
                    std::to_string(static_cast<int>(keyboardType)) +
                    " focusable=" + std::to_string(focusable ? 1 : 0) +
                    " locale=" + std::to_string(Settings::instance().get_keyboard_locale()));
    switch (keyboardType) {
    case COMPACT_PLUS:
        extended = true;
        setBackgroundColor(nvgRGBA(215, 118, 158, 240));
        setPaddingTop(10);
        setPaddingBottom(10);
        createFullLayout();
        break;
    case COMPACT:
        createEnglishLayout();
        break;
    case FULLSIZED:
        createFullLayout();
        break;
    case NUMPAD:
        createNumpadLayout();
        break;
    default:
        createEnglishLayout();
        break;
    }
    brls::Logger::info("KeyboardView: type={} extended={}",
                       static_cast<int>(keyboardType), extended);
    logKeyboardDiag("KeyboardView: ready type=" +
                    std::to_string(static_cast<int>(keyboardType)) +
                    " extended=" + std::to_string(extended ? 1 : 0) +
                    " rows=" + std::to_string(getChildren().size()));

    addGestureRecognizer(
        new TapGestureRecognizer([](TapGestureStatus status, Sound* sound) {}));
    addGestureRecognizer(new PanGestureRecognizer(
        [](PanGestureStatus status, Sound* sound) {}, PanAxis::ANY));
}

KeyboardView::~KeyboardView() {
    if (alive)
        *alive = false;
    if (rumblingActive && inputManager) {
        inputManager->sendRumble(0, 0, 0);
        rumblingActive = false;
    }
}

void KeyboardView::draw(NVGcontext* vg, float x, float y, float width,
                        float height, brls::Style style,
                        brls::FrameContext* ctx) {
    if (!loggedFirstDraw) {
        loggedFirstDraw = true;
        logKeyboardDiag("KeyboardView: firstDraw");
    }
    Box::draw(vg, x, y, width, height, style, ctx);

    if (rumblingActive && inputManager) {
        auto timeNow = std::chrono::high_resolution_clock::now();
        auto duration = std::chrono::duration_cast<std::chrono::milliseconds>(
                            timeNow - rumbleLastButtonClicked)
                            .count();
        if (duration >= 100) {
            inputManager->sendRumble(0, 0, 0);
            rumblingActive = false;
        }
    }
}

void KeyboardView::sendChanges(bool releaseAll) {
    // Press modifiers first and release them last for simultaneous touches.
    for (int phase = 0; phase < 3; ++phase) {
        for (int i = 0; i < _VK_KEY_MAX; ++i) {
            const auto key = static_cast<KeyboardKeys>(i);
            const bool down = !releaseAll && keysState[i];
            const bool modifier = key == VK_RCONTROL || key == VK_RSHIFT ||
                key == VK_LEFT_CTRL || key == VK_LEFT_SHIFT ||
                key == VK_LEFT_ALT || key == VK_RMENU || key == VK_LWIN;
            if (sent.keys[i] == down || phase != (modifier ? (down ? 0 : 2) : 1))
                continue;
            if (artemis::latency::sendKey(getKeyCode(key), down ? KEY_ACTION_DOWN : KEY_ACTION_UP, 0) == 0)
                sent.keys[i] = down;
        }
    }
    if (releaseAll)
        std::fill_n(keysState, _VK_KEY_MAX, false);
}

short KeyboardView::getKeyCode(KeyboardKeys key) {
    // The locale keyMapper is a *label* remap: the button drawn as "z" on the
    // German layout still carries VK_KEY_Y, which is exactly what a host set to
    // German renders as "z". The raw code is therefore already the code to
    // send -- do not remap it again here.
    return KeyboardCodes[key];
}

View* KeyboardView::getParentNavigationDecision(View* from, View* newFocus,
                                                FocusDirection direction) {
    if (newFocus && (direction == FocusDirection::UP ||
                     direction == FocusDirection::DOWN)) {
        View* source = Application::getCurrentFocus();
        void* currentparentUserData = source ? source->getParentUserData() : nullptr;

        Box* sourceParent = source ? source->getParent() : nullptr;
        Box* newParent = newFocus->getParent();

        if (!currentparentUserData || !sourceParent || !newParent ||
            sourceParent->getChildren().size() <= 1 ||
            newParent->getChildren().empty()) {
            return Box::getParentNavigationDecision(from, newFocus, direction);
        }

        const size_t currentFocusIndex = *((size_t*)currentparentUserData);
        const size_t srcMax = sourceParent->getChildren().size() - 1;
        const size_t dstMax = newParent->getChildren().size() - 1;
        const size_t clampedIndex = std::min(currentFocusIndex, srcMax);
        const size_t targetFocusIndex = std::min<size_t>(
            dstMax,
            static_cast<size_t>(round((float)clampedIndex / (float)srcMax * (float)dstMax)));

        return newParent->getChildren()[targetFocusIndex];
    }
    return Box::getParentNavigationDecision(from, newFocus, direction);
}

void KeyboardView::changeLang(int lang) {
    Settings::instance().set_keyboard_locale(lang);
    Settings::instance().save();
    KeyboardView::shiftUpdated.fire();
}

ButtonView* KeyboardView::createLocaleSelectorButton(float width) {
    auto* button = new ButtonView(this);
    button->charLabel->setText("\ue01d");
    button->charLabel->setFontSize(21);
    button->setMargins(4, 4, 4, 4);
    button->setWidth(width);
    button->event = [] {
        KeyboardView::ensureLocales();
        std::vector<std::string> names;
        names.reserve(locales.size());
        std::transform(locales.begin(), locales.end(), std::back_inserter(names),
                       [](const KeyboardLocale& locale) { return locale.name; });
        auto* dropdown = new Dropdown(
            "settings/select_language"_i18n, names,
            [](int selected) { KeyboardView::changeLang(selected); },
            Settings::instance().get_keyboard_locale());
        Application::pushActivity(new Activity(dropdown));
    };
    return button;
}

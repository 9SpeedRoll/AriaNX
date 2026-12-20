"""Exercise stream teardown, deferred activity pops and refresh behind a dialog."""
import subprocess
import tempfile
from pathlib import Path

src = Path(__file__).resolve().parents[1] / "app/src"
apps = (src / "app_list_view.cpp").read_text()
stream = (src / "streaming_view.cpp").read_text()
overlay = (src / "ingame_overlay_view.cpp").read_text()
session = (src / "streaming/MoonlightSessionLegacy.inc").read_text()


def routine(source, signature):
    start = source.index(signature)
    return source[start:source.index("\n}", start) + 2] + "\n"


fixture = r'''
#include <algorithm>
#include <cassert>
#include <functional>
#include <string>
#include <utility>
#include <vector>
#include "StreamUiLifecycle.hpp"
struct Activity {};
struct View {};
enum class TransitionAnimation { NONE };
std::vector<Activity*> stack;
std::function<void()> complete, deferred, cancel;
int stops, syncQuits, asyncQuits;
struct Application {
    static auto getActivitiesStack() { return stack; }
    static bool popActivity(TransitionAnimation, std::function<void()> cb) {
        assert(!complete && stack.size() > 1);
        complete = [cb] { stack.pop_back(); cb(); };
        return true;
    }
    static void quit() { assert(false); }
    static void notify(std::string) { assert(false); }
};
namespace brls { using ::Application; }
Activity dialog;
void showError(std::string error) {
    assert(error == "Connection lost");
    stack.push_back(&dialog);
}
void runCallback(std::function<void()>& cb) {
    assert(cb);
    std::exchange(cb, nullptr)();
}
template<class T> struct GSResult {
    bool isSuccess() const { return true; }
    std::string error() const { return {}; }
};
struct GameStreamClient {
    static GameStreamClient instance() { return {}; }
    void quitNow(int) { syncQuits++; }
    void quit(int address, std::function<void(GSResult<bool>)> cb) {
        assert(address == 42);
        asyncQuits++;
        cancel = [cb] { cb({}); };
    }
};
void LiStopConnection() { stops++; }
struct Output { void cleanup() {} };
std::atomic<void*> m_active_session;
struct MoonlightSession {
    static void* activeSession() { return m_active_session.load(); }
    int m_address = 42;
    bool m_stop_requested = false, m_restart_in_progress = false;
    Output *m_audio_renderer = nullptr, *m_video_decoder = nullptr;
    void stop(int, bool);
    void stopForApplicationExit();
};
struct MoonlightInputManager {
    static MoonlightInputManager instance() { return {}; }
    void setInputEnabled(bool) {}
    void dropInput() {}
};
struct Settings {
    static Settings instance() { return {}; }
    bool terminate_app_on_disconnect() { return false; }
};
namespace artemis::streaming { bool shouldTerminateHostOnApplicationExit() {return true;} }
#define ASYNC_RETAIN
#define ASYNC_RELEASE
#define ASYNC_TOKEN this
void delay(int, std::function<void()> cb) { deferred = cb; }
struct StreamingView {
    MoonlightSession* session;
    Activity* activity;
    bool terminated = false, pendingTeardownTerminateApp = false, teardownStarted = false;
    std::string pendingLaunchError;
    struct Loader {void setHidden(bool) {}} *loader = nullptr;
    void clearControllerRumble() {}
    void releaseInputBlock() {}
    void restoreGlobalSettingsIfNeeded() {}
    Activity* getParentActivity() {return activity;}
    void terminate(bool);
    void finishTeardown();
};
struct NVGcontext {};
struct Style {};
struct FrameContext {};
struct Box {
    void draw(NVGcontext*, float, float, float, float, Style, FrameContext*) {}
};
struct AppListView : Box {
    Activity* activity;
    bool streamWasActive = false, pendingAppRefresh = false, loading = false;
    StreamingView::Loader spinner, *loader = &spinner;
    int refreshes = 0;
    Activity* getParentActivity() { return activity; }
    bool canRefreshApps();
    void blockInput(bool) {}
    void updateAppList();
    void fetchAppList() { ++refreshes; }
    void draw(NVGcontext*, float, float, float, float, Style, FrameContext*);
    void frame() { draw(nullptr, 0, 0, 0, 0, {}, nullptr); }
};
struct Button {
    std::function<bool(View*)> click;
    void registerClickAction(std::function<bool(View*)> cb) {click = cb;}
    void setText(const char*) {}
};
const char* operator""_i18n(const char* s, size_t) {return s;}
struct LogoutTab {
    StreamingView* streamView;
    Button a,b, *disconnect=&a, *terminateButton=&b;
    void inflateFromXMLRes(const char*) {}
    LogoutTab(StreamingView*);
};
'''
fixture += routine(session, "void MoonlightSession::stop(")
fixture += routine(session, "void MoonlightSession::stopForApplicationExit(")
fixture += routine(stream, "void StreamingView::terminate(")
fixture += routine(stream, "static void dismissStreamActivities(")
fixture += routine(stream, "void StreamingView::finishTeardown(")
fixture += routine(overlay, "LogoutTab::LogoutTab(")
fixture += routine(apps, "bool AppListView::canRefreshApps(")
fixture += routine(apps, "void AppListView::updateAppList(")
fixture += routine(apps, "void AppListView::draw(")
fixture += r'''
int main() {
    Activity apps, video, menu;
    stack = {&apps, &video, &menu};
    MoonlightSession session;
    StreamingView view{&session, &video};
    LogoutTab tab(&view);
    assert(tab.terminateButton->click(nullptr));
    view.terminate(false); // a concurrent stream loss must not erase the click
    assert(stops == 0 && deferred);
    runCallback(deferred);
    assert(stops == 1 && asyncQuits == 1 && syncQuits == 0);
    while (complete)
        runCallback(complete);
    assert(stack.size() == 1 && stack.back() == &apps);
    assert(artemis::streaming::hostQuitPending);
    cancel();
    assert(!artemis::streaming::hostQuitPending);

    // A transparent error dialog leaves the app list drawing behind it.
    // Refreshing that grid moves controller focus away from the dialog.
    for (bool opensDuringDelay : {false, true}) {
        AppListView list{{}, &apps};
        artemis::streaming::markStreamUiClosed();
        if (opensDuringDelay) {
            list.frame();
            assert(deferred);
            showError("Connection lost");
            runCallback(deferred);
        } else {
            stack.push_back(&video);
            dismissStreamActivities(&video, "Connection lost");
            runCallback(complete);
        }
        assert(stack.back() == &dialog);
        list.frame();
        assert(!deferred && list.refreshes == 0);

        stack.pop_back();
        list.frame();
        runCallback(deferred);
        list.frame();
        assert(list.refreshes == 1 && !deferred);
    }

    MoonlightSession exiting;
    exiting.stopForApplicationExit();
    assert(syncQuits == 1);
}
'''
with tempfile.TemporaryDirectory() as work:
    cpp = Path(work) / "teardown.cpp"
    exe = Path(work) / "teardown.exe"
    cpp.write_text(fixture, encoding="utf-8")
    subprocess.run(["g++", "-std=c++20", "-I", str(src / "streaming"), str(cpp),
                    "-o", str(exe)], check=True)
    subprocess.run([str(exe)], check=True, timeout=5)
    print("Stream teardown passed")

#include "MoonlightSession.hpp"
#include "AVFrameHolder.hpp"
#include "FramePipelineTelemetry.hpp"
#include "GameStreamClient.hpp"
#include "InputManager.hpp"
#include "Settings.hpp"
#include "StreamDisconnectPolicy.hpp"
#include "StreamUiLifecycle.hpp"
#include "StreamProfileStore.hpp"
#include "borealis.hpp"
#include "../features/host/CodecCapabilities.hpp"
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
#include "../vpn/VpnFileLogger.hpp"
#include "LatencyDiagnostics.hpp"
#include "DiagnosticQueue.hpp"
namespace {
struct StreamLogRecord {
    std::string path;
    VpnFileLogger::Severity severity;
    std::string message;
};
artemis::streaming::DiagnosticQueue<StreamLogRecord, 32> streamLogs;
}
extern "C" void artemis_input_timing(unsigned*, unsigned*, unsigned*);
extern "C" void netbird_ice_diag(char* out, size_t cap);
extern "C" void artemis_fast_udp_enet_tx_stats(unsigned* cnt_out,
                                               unsigned* ms_out,
                                               unsigned* max_ms_out);
extern "C" void artemis_input_queue_stats(int* cur_out, int* peak_out);
#endif

static void stream_diag_log(
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    VpnFileLogger::Severity severity,
#else
    int,
#endif
    const std::string& message) {
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    if (!Settings::instance().record_diag_logs())
        return;
    if (streamLogs.submit({Settings::instance().working_dir() + "/stream_diag.log",
                           severity, message.substr(0, 1024)})) {
        brls::async([] {
            streamLogs.drain([](const StreamLogRecord& line) {
                VpnFileLogger::append(line.path, "Stream", line.severity, line.message);
            });
        });
    }
#else
    (void)message;
#endif
}
#include <mutex>
#include <string.h>

#if defined(PLATFORM_IOS) || defined(PLATFORM_VISIONOS)
extern void getWindowSize(int* w, int* h);
#endif

using namespace brls;

int m_video_format;
// Atomic so decoder/audio/connection worker threads never observe a torn or
// half-written pointer while the UI thread tears the session down. The object
// may still be destroyed after clear(), so callbacks must not dereference only
// on this null-check alone; see ActiveSessionGuard for the full pinning model.
static std::atomic<MoonlightSession*> m_active_session = nullptr;
static MoonlightSessionDecoderAndRenderProvider* m_provider = nullptr;

static MoonlightSession* active_session_ptr() noexcept {
    return m_active_session.load(std::memory_order_acquire);
}

MoonlightSession* MoonlightSession::activeSession() {
    return active_session_ptr();
}

void MoonlightSession::set_provider(
    MoonlightSessionDecoderAndRenderProvider* provider) {
    m_provider = provider;
}

MoonlightSession::MoonlightSession(const std::string& address, int app_id,
                                   std::string appUuid) {
    m_address = address;
    m_app_id = app_id;
    m_app_uuid = std::move(appUuid);
    m_input_only = m_app_uuid == ApolloRemoteInputUuid;
    m_apollo_launch_options.appUuid = m_app_uuid;
    m_active_session.store(this, std::memory_order_release);

    m_video_decoder = m_provider->video_decoder();
    m_video_renderer = m_provider->video_renderer();
    m_audio_renderer = m_provider->audio_renderer();
}

MoonlightSession::~MoonlightSession() {
    if (m_video_decoder) {
        delete m_video_decoder;
    }

    if (m_video_renderer) {
        delete m_video_renderer;
    }

    if (m_audio_renderer) {
        delete m_audio_renderer;
    }

    m_active_session.store(nullptr, std::memory_order_release);
}

// MARK: Connection callbacks

// Limelight reports stage failures synchronously on the LiStartConnection worker.
// Keep this out of TLS: the Switch build must not rely on tpidr_el0, which the
// console does not initialize for app threads.
static std::mutex g_connectionFailureMutex;
static int failedStage = STAGE_NONE;
static char rtspFailure[128];

void MoonlightSession::connection_stage_starting(int stage) {
    brls::Logger::info("MoonlightSession: Starting: {}", LiGetStageName(stage));
}

void MoonlightSession::connection_stage_complete(int stage) {
    brls::Logger::info("MoonlightSession: Complete: {}", LiGetStageName(stage));
}

void MoonlightSession::connection_stage_failed(int stage, int error_code) {
    {
        std::lock_guard<std::mutex> lock(g_connectionFailureMutex);
        failedStage = stage;
    }
    brls::Logger::error("MoonlightSession: Failed: {} with error code: {}", LiGetStageName(stage), error_code);
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    stream_diag_log(VpnFileLogger::Severity::Error,
                    std::string("stage_failed: ") + LiGetStageName(stage) +
                        " code=" + std::to_string(error_code));
#endif
}

void MoonlightSession::connection_started() {
    brls::Logger::info("MoonlightSession: Connection started");
    if (!active_session_ptr())
        return;

#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    {
        const auto& cfg = active_session_ptr()->m_config;
        char buf[160];
        snprintf(buf, sizeof(buf),
                 "connection_started res=%dx%d fps=%d bitrate=%d enc=0x%x pkt=%d",
                 cfg.width, cfg.height, cfg.fps, cfg.bitrate,
                 cfg.encryptionFlags, cfg.packetSize);
        stream_diag_log(VpnFileLogger::Severity::Info, buf);
    }
#endif

    active_session_ptr()->m_stop_requested = false;
    active_session_ptr()->m_is_active = true;
    active_session_ptr()->m_restart_in_progress = false;
}

void MoonlightSession::connection_terminated(int error_code) {
    brls::Logger::info("MoonlightSession: Connection terminated with code: {}", error_code);
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
    char iceBuf[512] = {0};
    if (active_session_ptr() && active_session_ptr()->uses_netbird())
        netbird_ice_diag(iceBuf, sizeof(iceBuf));
    stream_diag_log(VpnFileLogger::Severity::Error,
                    "connection_terminated code=" + std::to_string(error_code) +
                        (iceBuf[0] ? std::string(" | ") + iceBuf : ""));
#endif

    if (!active_session_ptr())
        return;

    const auto action = artemis::streaming::connectionTerminatedAction(
        active_session_ptr()->m_stop_requested,
        active_session_ptr()->m_restart_in_progress.load(), error_code);

    // Never LiStopConnection / start() here. This callback runs on a Moonlight
    // worker thread; tearing down deko3d there orange-screens the Switch when
    // the host deletes or closes the current app.
    active_session_ptr()->m_is_active = false;
    if (action == artemis::streaming::ConnectionTerminatedAction::MarkTerminated)
        active_session_ptr()->m_is_terminated = true;
}

void MoonlightSession::connection_log_message(const char* format, ...) {
    va_list arglist;
    va_start(arglist, format);
    char buffer[1024];
    const int size = vsnprintf(buffer, sizeof(buffer), format, arglist);
    va_end(arglist);

    if (size > 0) {
        brls::Logger::info("{}", buffer);
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
        if (Settings::instance().record_diag_logs()) {
            std::string line(buffer, strcspn(buffer, "\r\n"));
            if (!line.empty()) {
                const bool isSpam =
                    line.rfind("Control message took over", 0) == 0 ||
                    line == "Waiting for IDR frame" ||
                    line.rfind("Unrecoverable frame ", 0) == 0 ||
                    line.rfind("Network dropped ", 0) == 0 ||
                    line == "IDR frame request sent";
                bool emit = true;
                unsigned suppressed = 0;
                if (isSpam) {
                    static std::atomic<uint64_t> lastSpamMs{0};
                    static std::atomic<unsigned> suppressedSpam{0};
                    const uint64_t nowMs = LiGetMillis();
                    uint64_t prev = lastSpamMs.load(std::memory_order_relaxed);
                    if (nowMs - prev < 1000) {
                        suppressedSpam.fetch_add(1, std::memory_order_relaxed);
                        emit = false;
                    } else {
                        lastSpamMs.store(nowMs, std::memory_order_relaxed);
                        suppressed = suppressedSpam.exchange(0, std::memory_order_relaxed);
                    }
                }
                if (emit) {
                    if (suppressed > 0)
                        line += " (suppressed=" + std::to_string(suppressed) + ")";
                    stream_diag_log(VpnFileLogger::Severity::Info, "limelight: " + line);
                }
            }
        }
#endif
        // Keep only the method failure, never an RTSP URL or session data.
        if (strncmp(buffer, "RTSP ", 5) == 0 && strstr(buffer, "request failed")) {
            const auto length = std::min(strcspn(buffer, "\r\n"), sizeof(rtspFailure) - 1);
            std::lock_guard<std::mutex> lock(g_connectionFailureMutex);
            memcpy(rtspFailure, buffer, length);
            rtspFailure[length] = '\0';
        }
    }
}

void MoonlightSession::connection_rumble(unsigned short controller,
                                         unsigned short lowFreqMotor,
                                         unsigned short highFreqMotor) {
    MoonlightInputManager::instance().handleRumble(controller, lowFreqMotor,
                                                   highFreqMotor);
}

void MoonlightSession::connection_rumble_triggers(uint16_t controllerNumber,
                                                  uint16_t leftTriggerMotor,
                                                  uint16_t rightTriggerMotor) {
    // MoonlightInputManager::instance().handleRumbleTriggers(controllerNumber, leftTriggerMotor, rightTriggerMotor);
}

void MoonlightSession::connection_status_update(int connection_status) {
    if (active_session_ptr()) {
        const bool poor = connection_status == CONN_STATUS_POOR;
        const bool changed = active_session_ptr()->m_connection_status_is_poor != poor;
        active_session_ptr()->m_connection_status_is_poor = poor;
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
        if (changed) {
            char iceBuf[512] = {0};
            if (active_session_ptr()->uses_netbird())
                netbird_ice_diag(iceBuf, sizeof(iceBuf));
            stream_diag_log(poor ? VpnFileLogger::Severity::Warning
                                 : VpnFileLogger::Severity::Info,
                            std::string("status=") + (poor ? "POOR" : "OK") +
                                (iceBuf[0] ? std::string(" | ") + iceBuf : ""));
        }
#else
        (void)changed;
#endif
    }
}

void MoonlightSession::connection_set_hdr_mode(bool use_hdr) {
    if (active_session_ptr()) {
        active_session_ptr()->m_use_hdr = use_hdr;
    }
}

// MARK: Video decoder callbacks

int MoonlightSession::video_decoder_setup(int video_format, int width,
                                          int height, int redraw_rate,
                                          void* context, int dr_flags) {
    m_video_format = video_format;
    if (active_session_ptr() && !active_session_ptr()->m_input_only &&
        active_session_ptr()->m_video_decoder) {
        return active_session_ptr()->m_video_decoder->setup(
            video_format, width, height, redraw_rate, context, dr_flags);
    }
    return DR_OK;
}

void MoonlightSession::video_decoder_start() {
    if (active_session_ptr() && active_session_ptr()->m_video_decoder) {
        active_session_ptr()->m_video_decoder->start();
    }
}

void MoonlightSession::video_decoder_stop() {
    if (active_session_ptr() && active_session_ptr()->m_video_decoder) {
        active_session_ptr()->m_video_decoder->stop();
    }
}

void MoonlightSession::video_decoder_cleanup() {
    if (active_session_ptr() && active_session_ptr()->m_video_decoder) {
        active_session_ptr()->m_video_decoder->cleanup();
    }
}

int MoonlightSession::video_decoder_submit_decode_unit(PDECODE_UNIT decode_unit) {
    if (active_session_ptr() && active_session_ptr()->m_video_decoder) {
        return active_session_ptr()->m_video_decoder->submit_decode_unit(decode_unit);
    }
    return DR_OK;
}

// MARK: Audio callbacks

int MoonlightSession::audio_renderer_init(
    int audio_configuration, const POPUS_MULTISTREAM_CONFIGURATION opus_config,
    void* context, int ar_flags) {
    if (active_session_ptr() && !active_session_ptr()->m_input_only &&
        active_session_ptr()->m_audio_renderer) {
        return active_session_ptr()->m_audio_renderer->init(
            audio_configuration, opus_config, context, ar_flags);
    }
    return DR_OK;
}

void MoonlightSession::audio_renderer_start() {
    if (active_session_ptr() && active_session_ptr()->m_audio_renderer) {
        active_session_ptr()->m_audio_renderer->start();
    }
}

void MoonlightSession::audio_renderer_stop() {
    if (active_session_ptr() && active_session_ptr()->m_audio_renderer) {
        active_session_ptr()->m_audio_renderer->stop();
    }
}

void MoonlightSession::audio_renderer_cleanup() {
    if (active_session_ptr() && active_session_ptr()->m_audio_renderer) {
        active_session_ptr()->m_audio_renderer->cleanup();
    }
}

void MoonlightSession::audio_renderer_decode_and_play_sample(
    char* sample_data, int sample_length) {
    if (active_session_ptr() && active_session_ptr()->m_audio_renderer) {
        active_session_ptr()->m_audio_renderer->decode_and_play_sample(
            sample_data, sample_length);
    }
}

// MARK: MoonlightSession

void MoonlightSession::start(ServerCallback<bool> callback, bool is_sunshine) {
    m_is_sunshine = is_sunshine;
    m_stop_requested = false;
    m_is_terminated = false;

    LiInitializeStreamConfiguration(&m_config);

    int w = 0;
    int h = 0;
    const auto custom = artemis::streaming::StreamProfileStore::instance().get();
    if (custom.customResolutionEnabled) {
        w = custom.width;
        h = custom.height;
        brls::Logger::info("Artemis custom stream resolution: {}x{}", w, h);
    }     else {
        const int resolution = Settings::instance().resolution();
        h = resolution;
        w = artemis::streaming::streamWidthFromHeight(
            h, Settings::instance().aspect_ratio());
        if (resolution == -1) {
#if defined(PLATFORM_IOS) || defined(PLATFORM_VISIONOS)
            getWindowSize(&w, &h);
#else
            h = Application::windowHeight;
            w = Application::windowWidth;
#endif

            const int nativeResolutionScale = Settings::instance().native_resolution_scale();
            if (nativeResolutionScale != 100 && w > 0 && h > 0) {
                w = (w * nativeResolutionScale + 50) / 100;
                h = (h * nativeResolutionScale + 50) / 100;
            }
        }
    }

    // Video dimensions must be even for the decoder and common YUV formats.
    if ((h & 1) == 1)
        h += 1;
    if ((w & 1) == 1)
        w += 1;

    m_config.width = w;
    m_config.height = h;
    m_config.fps = Settings::instance().fps();
    if (m_apollo_launch_options.virtualDisplay &&
        m_apollo_launch_options.width > 0 &&
        m_apollo_launch_options.height > 0) {
        m_config.width = m_apollo_launch_options.width;
        m_config.height = m_apollo_launch_options.height;
        if (m_apollo_launch_options.refreshRate > 0)
            m_config.fps = m_apollo_launch_options.refreshRate;
    }
    m_config.clientRefreshRateX100 =
        artemis::stream::resolveClientRefreshRateX100(
            m_config.fps, Settings::instance().client_refresh_rate_x100());
    m_config.audioConfiguration =
        Settings::instance().stream_audio_configuration() ==
                STREAM_AUDIO_51_SURROUND
            ? AUDIO_CONFIGURATION_51_SURROUND
            : AUDIO_CONFIGURATION_STEREO;
    {
        const auto advanced =
            artemis::stream::AdvancedStreamOptionsStore::instance().get();
        m_config.packetSize =
            artemis::stream::resolveStreamPacketSize(advanced);
        // NetBird WireGuard default MTU is 1280; cap packetSize to 1024 so
        // video packets never IPv4-fragment into 2x WireGuard/TLS frames.
        if (uses_netbird() && m_config.packetSize > 1024)
            m_config.packetSize = 1024;
    }
    m_config.streamingRemotely = STREAM_CFG_AUTO;
    m_config.bitrate = Settings::instance().bitrate();
    m_config.encryptionFlags = Settings::instance().stream_encryption()
                                   ? (m_is_sunshine ? ENCFLG_ALL : ENCFLG_VIDEO)
                                   : ENCFLG_NONE;

    switch (Settings::instance().video_codec()) {
    case H264:
        m_config.supportedVideoFormats = artemis::stream::supportedVideoFormats(
            artemis::stream::StreamVideoCodec::H264,
            Settings::instance().request_hdr());
        break;
    case H265:
        m_config.supportedVideoFormats = artemis::stream::supportedVideoFormats(
            artemis::stream::StreamVideoCodec::H265,
            Settings::instance().request_hdr());
        break;
    case AV1:
        m_config.supportedVideoFormats = artemis::stream::supportedVideoFormats(
            artemis::stream::StreamVideoCodec::AV1,
            Settings::instance().request_hdr());
        break;
    default:
        break;
    }

    LiInitializeConnectionCallbacks(&m_connection_callbacks);
    m_connection_callbacks.stageStarting = connection_stage_starting;
    m_connection_callbacks.stageComplete = connection_stage_complete;
    m_connection_callbacks.stageFailed = connection_stage_failed;
    m_connection_callbacks.connectionStarted = connection_started;
    m_connection_callbacks.connectionTerminated = connection_terminated;
    m_connection_callbacks.logMessage = connection_log_message;
    m_connection_callbacks.rumble = connection_rumble;
    m_connection_callbacks.rumbleTriggers = connection_rumble_triggers;
    m_connection_callbacks.connectionStatusUpdate = connection_status_update;
#ifdef __SWITCH__
    m_connection_callbacks.setMotionEventState = MoonlightInputManager::setConsoleMotionRate;
#endif
    m_connection_callbacks.setHdrMode = connection_set_hdr_mode;

    LiInitializeVideoCallbacks(&m_video_callbacks);
    m_video_callbacks.setup = video_decoder_setup;
    m_video_callbacks.start = video_decoder_start;
    m_video_callbacks.stop = video_decoder_stop;
    m_video_callbacks.cleanup = video_decoder_cleanup;
    m_video_callbacks.submitDecodeUnit = video_decoder_submit_decode_unit;

    if (m_video_decoder)
        m_video_callbacks.capabilities = m_video_decoder->capabilities();

    LiInitializeAudioCallbacks(&m_audio_callbacks);
    m_audio_callbacks.init = audio_renderer_init;
    m_audio_callbacks.start = audio_renderer_start;
    m_audio_callbacks.stop = audio_renderer_stop;
    m_audio_callbacks.cleanup = audio_renderer_cleanup;
    m_audio_callbacks.decodeAndPlaySample = audio_renderer_decode_and_play_sample;

    if (m_audio_renderer)
        m_audio_callbacks.capabilities = m_audio_renderer->capabilities();

    GameStreamClient::instance().start(
        m_address, m_config, m_app_id, [this, callback](auto result) {
            if (result.isSuccess()) {
                m_config = result.value();
                brls::async([this, callback]() mutable {
                    auto m_data = GameStreamClient::instance().server_data(m_address);
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
                    m_netbird = m_data.netbirdProxy;
                    if (m_netbird && m_config.packetSize > 1024)
                        m_config.packetSize = 1024;
#endif

                    // Advisory: if the host does not advertise the requested
                    // codec profile, warn without blocking the stream. The manual
                    // codec choice remains authoritative.
                    const auto codecs = artemis::host::decodeServerCodecMask(
                        m_data.serverInfo.serverCodecModeSupport);
                    const artemis::host::CodecKind chosen =
                        Settings::instance().video_codec() == H264
                            ? artemis::host::CodecKind::H264
                            : (Settings::instance().video_codec() == AV1
                                   ? artemis::host::CodecKind::AV1
                                   : artemis::host::CodecKind::H265);
                    if (!artemis::host::supportsCodec(
                            codecs, chosen, Settings::instance().request_hdr())) {
                        brls::Logger::warning(
                            "MoonlightSession: host does not advertise the "
                            "requested codec (mask 0x{:X}); falling back to the "
                            "host's negotiated format",
                            m_data.serverInfo.serverCodecModeSupport);
                    }

                    {
                        std::lock_guard<std::mutex> lock(g_connectionFailureMutex);
                        failedStage = STAGE_NONE;
                        rtspFailure[0] = '\0';
                    }
                    const auto startedAt = LiGetMillis();
                    int result = LiStartConnection(
                        &m_data.serverInfo, &m_config, &m_connection_callbacks,
                        &m_video_callbacks, &m_audio_callbacks, NULL, 0, NULL, 0);

                    std::string detail;
                    int stage = STAGE_NONE;
                    {
                        std::lock_guard<std::mutex> lock(g_connectionFailureMutex);
                        stage = failedStage;
                        if (stage == STAGE_RTSP_HANDSHAKE && rtspFailure[0])
                            detail = rtspFailure;
                        else if (stage != STAGE_NONE)
                            detail = fmt::format("{} ({})", LiGetStageName(stage), result);
                        else if (result != 0)
                            detail = fmt::format("({})", result);
                    }
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
                    if (m_data.netbirdProxy) {
                        VpnFileLogger::append(
                            Settings::instance().working_dir() + "/vpn.log", "NetBird",
                            result ? VpnFileLogger::Severity::Error : VpnFileLogger::Severity::Info,
                            fmt::format("Stream setup in {} ms, {}", LiGetMillis() - startedAt,
                                        result ? detail : "connected"));
                    }
#else
                    (void)startedAt;
#endif
                    brls::sync([callback, result, stage, detail] {
                        if (result != 0) {
                            // Do not LiStopConnection here: this can still race
                            // the in-flight deko3d present. Mark dead and let
                            // StreamingView::terminate() stop on the next frame.
                            if (active_session_ptr()) {
                                active_session_ptr()->m_is_active = false;
                                active_session_ptr()->m_is_terminated = true;
                            }
                            const bool av1Failure = stage == STAGE_VIDEO_STREAM_START &&
                                Settings::instance().video_codec() == AV1;
                            auto message = av1Failure
                                ? "error/av1_decoder_unavailable"_i18n
                                : "error/stream_start"_i18n;
                            callback(GSResult<bool>::failure(message + "\n\n" + detail));
                        } else {
                            callback(GSResult<bool>::success(true));
                        }
                    });
                });
            } else {
                brls::Logger::error(
                    "MoonlightSession: Failed to start stream: {}",
                    result.error().c_str());
                callback(GSResult<bool>::failure(result.error()));
            }
        }, m_apollo_launch_options);
}

void MoonlightSession::stop(int terminate_app, bool sync_host_quit) {
    if (m_stop_requested)
        return;

    m_stop_requested = true;
    m_restart_in_progress = false;

    // Stop dispatching to callbacks as early as possible: worker threads check
    // the active pointer, so clearing it here (not only in the destructor)
    // narrows the window in which they could keep dereferencing this session.
    m_active_session.store(nullptr, std::memory_order_release);

    // Sunshine can leave the host session paused after LiStopConnection alone
    // (community report: Moonlight-Switch #215). Always cancel for Sunshine so
    // other clients can reconnect without restarting the host service.
    if (terminate_app) {
        if (sync_host_quit)
            GameStreamClient::instance().quitNow(m_address);
        else {
            artemis::streaming::hostQuitPending = true;
            GameStreamClient::instance().quit(m_address, [](const GSResult<bool>& result) {
                artemis::streaming::hostQuitPending = false;
                if (!result.isSuccess())
                    brls::Application::notify(result.error());
            });
        }
    }

    LiStopConnection();

    // m_active_session is cleared above, so LiStopConnection's
    // VideoCallbacks.cleanup / AudioCallbacks.cleanup callbacks see no active
    // session and skip their work. All stream threads are joined now, so run
    // the decoder/audio teardown directly while `this` is still alive;
    // otherwise the FFmpeg decoder (context, hardware device, frame pool) and
    // the audio output are leaked on every disconnect/terminate.
    if (m_video_decoder)
        m_video_decoder->cleanup();
    if (m_audio_renderer)
        m_audio_renderer->cleanup();
}

void MoonlightSession::stopForApplicationExit() {
    stop(/*terminate_app=*/1, /*sync_host_quit=*/true);
}

void MoonlightSession::restart() {
    // The FFmpeg decoder can call from a streaming worker. The UI owns HID
    // and can stop the old transport without joining its own callback.
    m_restart_requested.store(true);
}

void MoonlightSession::processPendingRestart() {
    if (!m_is_active.load() || !m_restart_requested.exchange(false))
        return;
    restartWithApolloOptions(m_apollo_launch_options, [](const GSResult<bool>& result) {
        if (result.isSuccess()) {
            brls::Logger::info("MoonlightSession: Reconnected");
        } else {
            brls::Logger::info("MoonlightSession: Reconnection failed");
            if (active_session_ptr()) {
                active_session_ptr()->m_is_active = false;
                active_session_ptr()->m_is_terminated = true;
            }
        }
    });
}

void MoonlightSession::restartWithApolloOptions(
    APOLLO_LAUNCH_OPTIONS options, ServerCallback<bool> callback) {
    m_is_active.store(false);
    m_is_terminated.store(false);
    m_restart_in_progress.store(true);
    LiStopConnection();
    // Old control/decoder callbacks have stopped. Clear their motion requests
    // and announce all connected pads again to the new transport.
    m_restart_requested.store(false);
    MoonlightInputManager::instance().resetForNewSession();
    m_apollo_launch_options = std::move(options);

    start([callback](const GSResult<bool>& result) {
        if (active_session_ptr())
            active_session_ptr()->m_restart_in_progress = false;
        callback(result);
    }, m_is_sunshine);
}

void MoonlightSession::draw(NVGcontext* vg, int width, int height) {
    if (!artemis::streaming::shouldPresentStreamFrame(m_is_terminated.load(),
                                                      m_is_active.load()))
        return;

    if (!m_input_only && m_video_decoder && m_video_renderer) {
        AVFrameHolder::instance().get(
            [this, vg, width, height](AVFrame* frame) {
                m_video_renderer->draw(vg, width, height, frame, m_video_format);
            });

        const uint64_t now = LiGetMillis();
        if (m_last_stats_update_ms == 0 || now - m_last_stats_update_ms >= 250) {
            m_session_stats.video_decode_stats = *m_video_decoder->video_decode_stats();
            m_session_stats.video_render_stats = *m_video_renderer->video_render_stats();
            m_last_stats_update_ms = now;
        }
#if defined(__SWITCH__) && defined(ENABLE_NETBIRD)
        static uint64_t lastDiagMs = 0;
        if (Settings::instance().record_diag_logs() && (lastDiagMs == 0 || now - lastDiagMs >= 1000)) {
            lastDiagMs = now;
            uint32_t rtt = 0, rttVar = 0;
            LiGetEstimatedRttInfo(&rtt, &rttVar);
            auto& holder = AVFrameHolder::instance();
            const auto pipe = artemis::streaming::FramePipelineTelemetry::instance().snapshot();
            holder.updatePresentCostMs(pipe.renderMsP95, pipe.gpuSubmitMsP95,
                                       pipe.havePresentCostSamples);
            char line[1024];
            char iceBuf[512] = {0};
            unsigned etxCnt = 0, etxMs = 0, etxMax = 0;
            int inqCur = 0, inqPeak = 0;
            artemis_input_queue_stats(&inqCur, &inqPeak);
            if (m_netbird.load()) {
                netbird_ice_diag(iceBuf, sizeof(iceBuf));
                artemis_fast_udp_enet_tx_stats(&etxCnt, &etxMs, &etxMax);
            }
            const auto& ds = m_session_stats.video_decode_stats;
            const auto stats = holder.diagnosticStats();
            snprintf(line, sizeof(line),
                     "tick rx=%.1f dfps=%.1f ren=%.1f dec=%.1fms ddly=%.0fms reasm=%.1fms "
                     "q=%zu drop=%zu(ovf=%zu,skip=%zu) empty=%zu hold=%zu "
                     "jit=%.1fms rtt=%u+%ums inq=%d/%d etx=%u/%ums(m%ums) poor=%d nb=%d%s%s",
                     ds.current_host_fps, ds.current_decoded_fps,
                     m_session_stats.video_render_stats.rendered_fps,
                     ds.current_decoding_time, ds.current_decoder_delay,
                     ds.current_receive_time,
                     stats.depth, stats.dropped, stats.overflow, stats.skipped,
                     stats.empty, stats.holds, stats.jitterMs, rtt, rttVar,
                     inqCur, inqPeak, etxCnt, etxMs, etxMax,
                     m_connection_status_is_poor ? 1 : 0,
                     m_netbird.load() ? 1 : 0,
                     iceBuf[0] ? " | " : "", iceBuf);
            stream_diag_log(VpnFileLogger::Severity::Info, line);
            using namespace artemis::latency;
            unsigned sends, maxUs, overflow;
            artemis_input_timing(&sends, &maxUs, &overflow);
            const auto c = artemis::streaming::FramePipelineTelemetry::instance().takeCadence();
            snprintf(line, sizeof(line),
                     "latency immediate=%u beforeGate=%u queueEmaMs=%.2f clientEmaMs=%.2f "
                     "renderEstMs=%.2f gpuSubmitEstMs=%.2f pushLockMaxUs=%u popLockMaxUs=%u "
                     "gpuWaits=%u gpuWaitMaxUs=%u inputSends=%u inputWaitMaxUs=%u inputOverflow=%u "
                     "cleanups=%u releasedKeys=%u keyErrors=%u "
                     "logSkipped=%u cadence in=%u decoded=%u fresh=%u repeat=%u "
                     "assemblyMaxMs=%.2f freshMaxMs=%.2f "
                     "gaps(short/long/maxMs) rx=%u/%u/%.1f ready=%u/%u/%.1f out=%u/%u/%.1f draw=%u/%u/%.1f "
                     "refillTotal(<=2ms/2-5ms/>5ms)=%zu/%zu/%zu assembledAtMiss=%zu decodedAtMiss=%zu starvationMaxMs=%.2f kbType=%d",
                     selected.exchange(0), early.exchange(0), pipe.queueWaitMs,
                     pipe.clientPipelineMs, pipe.renderMsP95, pipe.gpuSubmitMsP95,
                     pushUs.exchange(0), popUs.exchange(0), gpuWaits.exchange(0),
                     gpuWaitUs.exchange(0), sends, maxUs, overflow,
                     cleanups.exchange(0), releases.exchange(0), keyErrors.exchange(0),
                     streamLogs.takeSkipped(), c.frames, c.outputs, c.fresh, c.repeats,
                     c.assemblyMaxMs, c.ageMaxMs,
                     c.received.shortGaps, c.received.longGaps, c.received.maxMs,
                     c.assembled.shortGaps, c.assembled.longGaps, c.assembled.maxMs,
                     c.decoded.shortGaps, c.decoded.longGaps, c.decoded.maxMs,
                     c.draws.shortGaps, c.draws.longGaps, c.draws.maxMs,
                     stats.misses.within2, stats.misses.within5, stats.misses.later,
                     stats.misses.assembled, stats.misses.decoded, stats.misses.longestMs,
                     lastKeyboardType.load(std::memory_order_relaxed));
            stream_diag_log(VpnFileLogger::Severity::Info, line);
            if (m_audio_renderer) {
                const auto audio = m_audio_renderer->takeDiagnostics();
                if (!audio.empty())
                    stream_diag_log(VpnFileLogger::Severity::Info, audio);
            }
        }
#endif
    }
}

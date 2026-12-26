use crate::Renderer;
use artemis_decoder::{Platform, SLICES_PER_FRAME};
use artemis_stream::{DecodeResult, DecodeUnit, VideoFormat, VideoRenderer};

/// Limelight's CAPABILITY_REFERENCE_FRAME_INVALIDATION_HEVC.
const INVALIDATION_HEVC: u32 = 0x4;

/// The host may repair a loss from an older picture instead of a keyframe.
/// HEVC only: Rubylight records damaged pictures with H.264 on some decoders.
fn capabilities(platform: Platform, disabled: bool) -> u32 {
    let invalidation = matches!(platform, Platform::Switch | Platform::Windows) && !disabled;
    u32::from(platform.direct_submit()) | if invalidation { INVALIDATION_HEVC } else { 0 }
}

impl Renderer {
    /// Set the host slice request before the RTSP handshake. A later decoder
    /// fallback cannot renegotiate an already running stream.
    pub fn with_slice_threads(mut self, enabled: bool) -> Self {
        self.slice_threads = enabled;
        self
    }
}

impl VideoRenderer for Renderer {
    fn capabilities(&self) -> u32 {
        // Return to keyframe recovery with ARIA_RFI=0, or on Switch, which
        // has no environment to set, with an empty no-rfi file.
        let disabled = std::env::var_os("ARIA_RFI").is_some_and(|v| v == "0")
            || cfg!(target_os = "horizon")
                && std::path::Path::new("sdmc:/switch/AriaNX/no-rfi").exists();
        let slices = if self.slice_threads {
            SLICES_PER_FRAME
        } else {
            1
        };
        capabilities(Platform::current(), disabled) | (u32::from(slices) << 24)
    }

    fn setup(&self, format: VideoFormat) -> i32 {
        if self.configure(format.format, format.width, format.height, format.fps) {
            0
        } else {
            -1
        }
    }

    fn start(&self) {
        self.begin()
    }

    fn submit(&self, frame: DecodeUnit<'_>) -> DecodeResult {
        if self.enqueue_unit(
            frame.number,
            frame.idr,
            frame.presentation_us,
            frame.fragments.iter().map(|fragment| fragment.bytes),
            Some(crate::telemetry::Transport::from(&frame)),
        ) {
            DecodeResult::Ok
        } else {
            DecodeResult::NeedIdr
        }
    }

    fn stop(&self) {
        self.halt()
    }
    fn cleanup(&self) {
        self.halt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalidation_is_offered_for_hevc_on_switch_and_windows_only() {
        for platform in [Platform::Switch, Platform::Windows] {
            assert_eq!(capabilities(platform, false) & 0x46, INVALIDATION_HEVC);
            assert_eq!(capabilities(platform, true) & 0x46, 0);
        }
        for platform in [
            Platform::Linux,
            Platform::Apple,
            Platform::Android,
            Platform::Other,
        ] {
            assert_eq!(capabilities(platform, false) & 0x46, 0);
        }
        assert_eq!(capabilities(Platform::Switch, false) & 1, 0);
    }
}

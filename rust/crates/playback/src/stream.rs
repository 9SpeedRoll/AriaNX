use crate::Renderer;
use artemis_decoder::{Platform, SLICES_PER_FRAME};
use artemis_stream::{DecodeResult, DecodeUnit, VideoFormat, VideoRenderer};

impl VideoRenderer for Renderer {
    fn capabilities(&self) -> u32 {
        (u32::from(SLICES_PER_FRAME) << 24) | u32::from(Platform::current().direct_submit())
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

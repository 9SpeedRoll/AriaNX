//! HDR negotiation depends on the complete presentation path. An imported
//! profile's request and a decoder's Main10 support alone are insufficient.

/// The Switch uses R8/RG8 video planes and RGBA8 render targets in both
/// handheld and docked modes. No HDR swapchain or output signalling exists.
pub const DEKO3D_HDR: bool = false;

/// Only add Main10 to the selected codec's 8-bit mask. H.264 has no HDR
/// option. Keep the user's profile intact when a capability is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Main10 {
    pub hevc: bool,
    pub av1: bool,
}

impl Main10 {
    /// `server_modes` is ServerCodecModeSupport, not the VIDEO_FORMAT mask.
    /// In particular AV1 Main10 has a different bit in the two namespaces.
    pub fn for_stream(
        requested: bool,
        vibepollo: bool,
        server_modes: u32,
        hdr_output: bool,
    ) -> Self {
        if !requested || !vibepollo || !hdr_output {
            return Self::default();
        }
        Self {
            hevc: server_modes & 0x0200 != 0,
            av1: server_modes & 0x0002_0000 != 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_hdr_request_cannot_override_switch_output_or_host_capabilities() {
        let sdr = Main10::default();
        assert_eq!(Main10::for_stream(true, true, u32::MAX, DEKO3D_HDR), sdr);
        assert_eq!(Main10::for_stream(true, false, u32::MAX, true), sdr);
        assert_eq!(Main10::for_stream(false, true, u32::MAX, true), sdr);
        // 8-bit, HEVC RExt, AV1 High and VIDEO_FORMAT_AV1_MAIN10 are not
        // evidence of a server advertising either supported Main10 profile.
        assert_eq!(Main10::for_stream(true, true, 0x007d_2101, true), sdr);
        assert_eq!(
            Main10::for_stream(true, true, 0x200, true),
            Main10 {
                hevc: true,
                av1: false
            }
        );
        assert_eq!(
            Main10::for_stream(true, true, 0x20000, true),
            Main10 {
                hevc: false,
                av1: true
            }
        );
        assert_eq!(
            Main10::for_stream(true, true, 0x20200, true),
            Main10 {
                hevc: true,
                av1: true
            }
        );
    }
}

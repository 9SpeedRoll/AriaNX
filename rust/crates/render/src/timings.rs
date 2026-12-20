use artemis_video::stats::PassTimes;

#[derive(Clone, Copy, Debug)]
pub struct Timings {
    /// True when the draw used just the NV12 shader, independent of how the
    /// planes were supplied. Includes fallback after an optional allocation fails.
    pub direct: bool,
    /// GPU times sampled at most ten times per second, after the existing fence.
    pub passes: PassTimes,
    /// CPU time to finish and submit the command list and signal the fence.
    pub gpu_submit_us: Option<u64>,
    /// CPU time in existing deko3d calls. Independent of sampled GPU passes.
    pub fence_us: u64,
    pub acquire_us: u64,
    pub present_us: u64,
}

#[derive(Default)]
#[repr(C)]
pub(super) struct RawTimings {
    pub(super) submit_ns: u64,
    pub(super) direct: u32,
    stages: [u32; 4],
    count: u32,
    duration_ns: [u64; 4],
    fence_ns: u64,
    acquire_ns: u64,
    present_ns: u64,
}

const _: () = {
    assert!(std::mem::size_of::<RawTimings>() == 88);
    assert!(std::mem::offset_of!(RawTimings, fence_ns) == 64);
    assert!(std::mem::offset_of!(RawTimings, duration_ns) == 32);
};

impl From<RawTimings> for Timings {
    fn from(raw: RawTimings) -> Self {
        let direct = raw.direct != 0;
        let mut result = Self {
            direct,
            passes: PassTimes::default(),
            gpu_submit_us: Some(raw.submit_ns / 1000),
            fence_us: raw.fence_ns / 1000,
            acquire_us: raw.acquire_ns / 1000,
            present_us: raw.present_ns / 1000,
        };
        let n = raw.count as usize;
        // A sampled frame may have retired during an overlay upload. Don't
        // attribute a filtered draw to a direct-only window, or vice versa.
        if !(1..=4).contains(&n) || direct != (n == 1) || raw.stages[0] != 1 {
            return result;
        }
        let times = &raw.duration_ns[..n];
        let mut passes = PassTimes::default();
        for (&stage, ns) in raw.stages[1..n].iter().zip(&times[1..]) {
            // Shader indices in native/render.c. Stage 7 is the presentation
            // pass with dithering enabled. Plain presentation has no dither cost.
            match stage {
                2..=4 => passes.upscale_us = Some(ns / 1000),
                5 => passes.sharpen_us = Some(ns / 1000),
                6 => (),
                7 => passes.dither_us = Some(ns / 1000),
                _ => return result,
            }
        }
        // Sum before truncating so several short passes retain their cost.
        passes.gpu_us = Some(times.iter().sum::<u64>() / 1000);
        if !direct {
            passes.post_process_us = Some(times[1..].iter().sum::<u64>() / 1000);
        }
        result.passes = passes;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_passes_follow_the_submitted_shader_chain() {
        for shader in 2..=4 {
            let t = Timings::from(RawTimings {
                submit_ns: 24_000,
                direct: 0,
                count: 4,
                stages: [1, shader, 5, 7],
                duration_ns: [100_000, 201_800, 72_900, 400],
                ..Default::default()
            });
            assert!(!t.direct);
            assert_eq!(t.passes.gpu_us, Some(375));
            assert_eq!(t.passes.post_process_us, Some(275));
            assert_eq!(t.passes.upscale_us, Some(201));
            assert_eq!(t.passes.sharpen_us, Some(72));
            assert_eq!(t.passes.dither_us, Some(0));
        }
        let t = Timings::from(RawTimings {
            count: 3,
            stages: [1, 2, 6, 0],
            duration_ns: [1000, 2000, 3000, 0],
            ..Default::default()
        });
        assert_eq!(t.passes.sharpen_us, None);
        assert_eq!(t.passes.dither_us, None);
        assert_eq!(t.passes.post_process_us, Some(5));
    }

    #[test]
    fn cpu_waits_are_reported_even_without_gpu_counters() {
        let t = Timings::from(RawTimings {
            submit_ns: 3000,
            fence_ns: 5_765_321,
            acquire_ns: 16_667_000,
            present_ns: 33_100,
            ..Default::default()
        });
        assert_eq!((t.fence_us, t.acquire_us, t.present_us), (5765, 16667, 33));
        assert_eq!(t.gpu_submit_us, Some(3));
        assert_eq!(t.passes.gpu_us, None);
    }

    #[test]
    fn sparse_samples_never_manufacture_a_zero_gpu_measurement() {
        for count in [0, 1, 2, 5] {
            let t = Timings::from(RawTimings {
                direct: 1,
                count,
                stages: [1, 6, 0, 0],
                duration_ns: [52_000, 100, 0, 0],
                ..Default::default()
            });
            assert!(t.direct);
            assert_eq!(t.passes.gpu_us, (count == 1).then_some(52));
            assert_eq!(t.passes.post_process_us, None);
        }
    }
}

use artemis_decoder::{PixelFormat, Plane, SoftwareFrame};
use artemis_playback::{Fence, Uploads};
use std::cell::Cell;

struct TestFence<'a>(&'a Cell<bool>);
impl Fence for TestFence<'_> {
    fn is_complete(&self) -> bool {
        self.0.get()
    }
    fn wait(&mut self) {
        assert!(!self.is_complete());
        self.0.set(true);
    }
}

#[test]
fn gpu_slots_are_not_reused_before_their_fences_and_drop_waits() {
    let image = || {
        SoftwareFrame {
            width: 2,
            height: 2,
            format: PixelFormat::Nv12,
            color: Default::default(),
            planes: [
                Plane {
                    data: &[16; 4],
                    stride: 2,
                },
                Plane {
                    data: &[128; 2],
                    stride: 2,
                },
                Plane::default(),
            ],
        }
        .to_nv12()
        .unwrap()
    };
    let first = Cell::new(false);
    let second = Cell::new(false);
    let mut uploads = Uploads::new(1).unwrap();
    uploads
        .try_submit(image(), |frame| {
            assert_eq!(frame.chroma(), &[128, 128]);
            TestFence(&first)
        })
        .unwrap();
    let pending = uploads
        .try_submit(image(), |_| panic!("still reading"))
        .unwrap_err();
    first.set(true);
    uploads.try_submit(pending, |_| TestFence(&second)).unwrap();
    assert!(!second.get());
    drop(uploads);
    assert!(second.get());
}

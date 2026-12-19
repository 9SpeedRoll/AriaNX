use artemis_decoder::{Format, MAX_PACKET_BYTES};
use artemis_playback::{channel, Receiver, Renderer};

fn running(capacity: usize) -> (Renderer, Receiver) {
    let (tx, rx) = channel(capacity).unwrap();
    assert!(tx.configure(1, 1280, 720, 60));
    tx.begin();
    (tx, rx)
}

fn push(tx: &Renderer, n: i32, idr: bool) -> bool {
    tx.enqueue(n, idr, 100, [b"packet".as_slice()].into_iter())
}

#[test]
fn reject_invalid_setup_and_shutdown_late_callbacks() {
    assert!(channel(0).is_none() && channel(17).is_none());
    let (tx, mut rx) = running(1);
    for (format, width, height, fps) in [
        (0x10001, 1, 2, 1),
        (0x101, 1, 2, 1),
        (1, 0, 2, 1),
        (1, 1, -1, 1),
        (1, 1, 2, 0),
    ] {
        assert!(!tx.configure(format, width, height, fps));
        tx.begin();
        assert!(!push(&tx, 1, true));
    }
    assert!(tx.configure(0x200, 1920, 1080, 30));
    assert!(!push(&tx, 1, true));
    tx.begin();
    assert!(push(&tx, 1, true));
    let packet = rx.pop().unwrap();
    assert_eq!(packet.config.format, Format::HevcMain10);
    assert_eq!(packet.config.fps, 30);
    drop(rx);
    assert!(!push(&tx, 2, true));
    assert!(!tx.configure(1, 1280, 720, 60));
}

#[test]
fn saturation_abandons_broken_prediction_chain_and_accepts_next_idr() {
    let (tx, mut rx) = running(2);
    assert!(!push(&tx, 0, false));
    assert!(push(&tx, 1, true));
    let old = rx.pop().unwrap();
    assert!(push(&tx, 2, false));
    assert!(push(&tx, 3, false));
    assert!(!push(&tx, 4, false));
    assert!(rx.pop().is_none());
    assert!(!rx.is_current(old.generation));
    assert!(!push(&tx, 5, false));
    assert!(push(&tx, 6, true));
    assert!(push(&tx, 7, false));
    assert!(push(&tx, 8, true));
    rx.request_idr(old.generation);
    let fresh = rx.pop().unwrap();
    assert_eq!(fresh.number, 8);
    assert!(rx.pop().is_none());
    rx.request_idr(fresh.generation);
    assert!(!push(&tx, 9, false));
    assert!(push(&tx, 10, true));
}

#[test]
fn empty_or_oversized_units_request_new_keyframes() {
    let (tx, mut rx) = running(2);
    let data = vec![7; MAX_PACKET_BYTES - 1];
    assert!(tx.enqueue(1, true, 0, [data.as_slice()].into_iter()));
    assert_eq!(rx.pop().unwrap().bytes.len(), data.len());
    assert!(!tx.enqueue(2, false, 0, [data.as_slice(), &[0]].into_iter()));
    assert!(!push(&tx, 3, false));
    assert!(!tx.enqueue(4, true, 0, core::iter::empty()));
    assert!(rx.pop().is_none());
}

#[test]
fn overlapping_delta_copies_cannot_be_published_out_of_order() {
    let (tx, mut rx) = running(3);
    assert!(push(&tx, 1, true));
    let overlapping = core::iter::once_with(|| {
        assert!(!push(&tx, 3, false));
        b"second".as_slice()
    });
    assert!(!tx.enqueue(2, false, 0, overlapping));
    assert!(rx.pop().is_none());
    assert!(!push(&tx, 4, false));
    assert!(push(&tx, 5, true));
}

#[test]
fn reconfiguration_while_copying_discards_old_fragments() {
    let (tx, mut rx) = running(2);
    std::thread::scope(|scope| {
        let fragments = core::iter::once_with(|| {
            scope
                .spawn(|| {
                    tx.halt();
                    assert!(tx.configure(0x100, 1920, 1080, 30));
                    tx.begin();
                    assert!(push(&tx, 2, true));
                })
                .join()
                .unwrap();
            b"old".as_slice()
        });
        assert!(!tx.enqueue(1, true, 0, fragments));
    });
    let current = rx.pop().unwrap();
    assert_eq!(current.number, 2);
    assert_eq!(current.config.format, Format::Hevc);
    drop(tx);
    assert!(!rx.is_current(current.generation));
}

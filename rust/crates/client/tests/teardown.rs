use artemis_client::session::{Output, Phase, Session, Stop};
use std::{cell::RefCell, rc::Rc};

#[derive(Default, Clone)]
struct Trace(Rc<RefCell<Vec<&'static str>>>);
impl Trace {
    fn log(&self, name: &'static str) {
        self.0.borrow_mut().push(name);
    }
    fn events(&self) -> Vec<&'static str> {
        self.0.borrow().clone()
    }
}
impl Output for Trace {
    fn drain_host_quit(&mut self) {
        self.log("drain")
    }
    fn release_input_and_rumble(&mut self) {
        self.log("release")
    }
    fn detach_callbacks(&mut self) {
        self.log("detach")
    }
    fn quit_host(&mut self, sync: bool) {
        self.log(if sync { "sync" } else { "async" })
    }
    fn stop_connection(&mut self) {
        self.log("join")
    }
    fn cleanup_video(&mut self) {
        self.log("video")
    }
    fn cleanup_audio(&mut self) {
        self.log("audio")
    }
    fn restore_settings(&mut self) {
        self.log("restore")
    }
    fn dismiss_stream(&mut self) {
        self.log("dismiss")
    }
    fn refresh_apps(&mut self) {
        self.log("refresh")
    }
}

#[test]
fn exit_before_or_after_quit_dispatch_waits_for_one_cancel() {
    for dispatch in [false, true] {
        let trace = Trace::default();
        let mut session = Session::new(trace.clone(), false);
        session.started();
        session.request_stop(Stop::Terminate);
        if dispatch {
            session.between_frames();
            session.request_stop(Stop::Exit);
            session.quit_finished();
        }
        drop(session);
        let events = trace.events();
        assert_eq!(events.contains(&"async"), dispatch);
        assert_eq!(events.contains(&"sync"), !dispatch);
        assert_eq!(
            events.iter().filter(|&&e| e == "drain").count(),
            usize::from(dispatch)
        );
        assert!(!events.contains(&"refresh"));
    }
}

#[test]
fn concurrent_disconnect_preserves_terminate_and_defers_cleanup() {
    let trace = Trace::default();
    let mut session = Session::new(trace.clone(), false);
    assert!(!session.can_present());
    session.started();
    assert!(session.can_present());
    let callback = session.callback();
    session.request_stop(Stop::Terminate);
    std::thread::spawn(move || callback.notify(1))
        .join()
        .unwrap();
    session.request_stop(Stop::Disconnect);
    assert!(!session.can_present());
    assert_eq!(trace.events(), ["release"]);
    session.between_frames();
    session.between_frames();
    assert_eq!(session.phase(), Phase::AwaitingQuit);
    session.quit_finished();
    session.quit_finished();
    drop(session);
    assert_eq!(
        trace.events(),
        ["release", "detach", "async", "join", "video", "audio", "restore", "dismiss", "refresh"]
    );
}

#[test]
fn planned_restart_ignores_old_workers_but_new_failure_stops_presentation() {
    let trace = Trace::default();
    let mut session = Session::new(trace.clone(), false);
    session.started();
    let old = session.callback();
    assert!(session.restart());
    old.notify(-1);
    let next = session.between_frames().unwrap();
    session.started();
    old.notify(0);
    assert!(session.can_present());
    next.notify(0);
    assert!(!session.can_present());
    session.between_frames();
    assert_eq!(session.phase(), Phase::Closed);
    assert_eq!(
        trace.events(),
        [
            "release", "detach", "join", "video", "audio", "release", "detach", "join", "video",
            "audio", "restore", "dismiss", "refresh"
        ]
    );
}

#[test]
fn failure_while_starting_and_exit_are_distinct() {
    for terminate in [false, true] {
        let trace = Trace::default();
        let mut session = Session::new(trace.clone(), terminate);
        session.callback().notify(-1);
        session.started();
        assert!(!session.can_present());
        session.between_frames();
        assert!(!trace.events().contains(&"async"));
        assert_eq!(trace.events().last(), Some(&"refresh"));
        assert!(!trace.events().contains(&"sync"));
    }
    let trace = Trace::default();
    let mut session = Session::new(trace.clone(), false);
    session.request_stop(Stop::Disconnect);
    session.request_stop(Stop::Exit);
    drop(session);
    assert_eq!(
        trace.events(),
        ["release", "detach", "sync", "join", "video", "audio", "restore", "dismiss"]
    );
}

#[test]
fn only_user_disconnect_honors_the_terminate_preference() {
    let trace = Trace::default();
    let mut session = Session::new(trace.clone(), true);
    session.started();
    session.request_stop(Stop::Disconnect);
    session.between_frames();
    assert_eq!(session.phase(), Phase::AwaitingQuit);
    assert!(!trace.events().contains(&"refresh"));
    session.quit_finished();
    assert_eq!(trace.events().last(), Some(&"refresh"));
}

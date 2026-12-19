//! Stream ownership stays with the event loop. Native callbacks only signal
//! their own attempt, so a late disconnect cannot stop its replacement.
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Default)]
pub struct Disconnect(Arc<OnceLock<i32>>);

impl Disconnect {
    pub fn notify(&self, code: i32) {
        let _ = self.0.set(code);
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Stop {
    ConnectionLost,
    Disconnect,
    Terminate,
    Exit,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Phase {
    Starting,
    Live,
    Restarting,
    Stopping(Stop),
    AwaitingQuit,
    Closed,
}

/// The frontend implements these on the UI thread. stop_connection must
/// join native workers before decoder and audio resources can be freed.
pub trait Output {
    fn release_input_and_rumble(&mut self);
    fn detach_callbacks(&mut self);
    fn quit_host(&mut self, synchronous: bool);
    /// Join the previously dispatched /cancel without issuing another request.
    /// The worker must finish independently of callbacks on this UI thread.
    fn drain_host_quit(&mut self);
    fn stop_connection(&mut self);
    fn cleanup_video(&mut self);
    fn cleanup_audio(&mut self);
    fn restore_settings(&mut self);
    fn dismiss_stream(&mut self);
    fn refresh_apps(&mut self);
}

pub struct Session<O: Output> {
    output: O,
    phase: Phase,
    signal: Disconnect,
    terminate_on_disconnect: bool,
    // The creator must be the UI thread. Even Drop may release GPU resources.
    ui_thread: PhantomData<Rc<()>>,
}

impl<O: Output> Session<O> {
    pub fn new(output: O, terminate_on_disconnect: bool) -> Self {
        Self {
            output,
            phase: Phase::Starting,
            signal: Disconnect::default(),
            terminate_on_disconnect,
            ui_thread: PhantomData,
        }
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn callback(&self) -> Disconnect {
        self.signal.clone()
    }
    pub fn started(&mut self) {
        if self.phase == Phase::Starting && self.signal.0.get().is_none() {
            self.phase = Phase::Live;
        }
    }
    pub fn can_present(&self) -> bool {
        self.phase == Phase::Live && self.signal.0.get().is_none()
    }
    pub fn restart(&mut self) -> bool {
        if !self.can_present() {
            return false;
        }
        self.phase = Phase::Restarting;
        self.output.release_input_and_rumble();
        true
    }

    /// May run during a frame. Defer destruction until after presentation.
    pub fn request_stop(&mut self, mut reason: Stop) {
        if reason == Stop::Disconnect && self.terminate_on_disconnect {
            reason = Stop::Terminate;
        }
        match self.phase {
            Phase::AwaitingQuit if reason == Stop::Exit => {
                self.output.drain_host_quit();
                self.phase = Phase::Closed;
                return;
            }
            Phase::AwaitingQuit | Phase::Closed => return,
            Phase::Stopping(old)
                if old == Stop::Exit
                    || matches!(reason, Stop::Disconnect | Stop::ConnectionLost) =>
            {
                return
            }
            Phase::Stopping(_) | Phase::Restarting => (),
            _ => self.output.release_input_and_rumble(),
        }
        self.phase = Phase::Stopping(reason);
    }

    /// Call between frames. A restart returns a new callback for the next launch.
    pub fn between_frames(&mut self) -> Option<Disconnect> {
        if matches!(self.phase, Phase::Starting | Phase::Live) && self.signal.0.get().is_some() {
            self.request_stop(Stop::ConnectionLost);
        }
        if !matches!(self.phase, Phase::Restarting | Phase::Stopping(_)) {
            return None;
        }
        self.output.detach_callbacks();
        let quit = matches!(self.phase, Phase::Stopping(Stop::Terminate | Stop::Exit));
        let exiting = self.phase == Phase::Stopping(Stop::Exit);
        if quit {
            self.output.quit_host(exiting);
        }
        self.output.stop_connection();
        self.output.cleanup_video();
        self.output.cleanup_audio();
        if self.phase == Phase::Restarting {
            self.signal = Disconnect::default();
            self.phase = Phase::Starting;
            return Some(self.callback());
        }
        self.output.restore_settings();
        self.output.dismiss_stream();
        if !quit {
            self.output.refresh_apps();
        }
        self.phase = if quit && !exiting {
            Phase::AwaitingQuit
        } else {
            Phase::Closed
        };
        None
    }

    /// Invoke on success or failure. A deleted app still requires a refresh.
    pub fn quit_finished(&mut self) {
        if self.phase == Phase::AwaitingQuit {
            self.phase = Phase::Closed;
            self.output.refresh_apps();
        }
    }
}

impl<O: Output> Drop for Session<O> {
    fn drop(&mut self) {
        // Dropping a failed attempt must never cancel a running host app.
        // Application exit is explicit, including when the UI closes mid-frame.
        match self.phase {
            Phase::AwaitingQuit | Phase::Stopping(Stop::Terminate) => self.request_stop(Stop::Exit),
            Phase::Stopping(_) => (),
            _ => self.request_stop(Stop::ConnectionLost),
        }
        self.between_frames();
    }
}

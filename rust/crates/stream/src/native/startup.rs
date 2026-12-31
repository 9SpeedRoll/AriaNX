use super::*;

type Interrupt = unsafe extern "C" fn();

enum Phase {
    Pending,
    AwaitStage(Interrupt),
    Running(Interrupt),
    Cancelled(Option<Interrupt>),
    Finished,
}

/// One connection attempt. Give its interrupt handle to the UI before
/// moving the startup guard onto the stream owner thread.
pub struct Startup {
    handle: InterruptHandle,
    #[cfg(target_os = "horizon")]
    pub(super) rubylight: Option<(bool, bool)>,
}

#[derive(Clone)]
pub struct InterruptHandle(Arc<Mutex<Phase>>);

impl Default for Startup {
    fn default() -> Self {
        Self {
            handle: InterruptHandle(Arc::new(Mutex::new(Phase::Pending))),
            #[cfg(target_os = "horizon")]
            rubylight: None,
        }
    }
}

impl Startup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.handle.clone()
    }

    #[cfg(target_os = "horizon")]
    pub fn with_rubylight(mut self, video_wifi: Option<bool>, auto_fec: bool) -> Self {
        self.rubylight = video_wifi.map(|wireless| (wireless, auto_fec));
        self
    }

    /// Like Stream::connect, but cancellation can be requested from another thread.
    pub fn connect(
        self,
        server: ServerInfo<'_>,
        options: StreamOptions,
        video: impl VideoRenderer,
        audio: impl AudioRenderer,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Stream, Error> {
        Stream::start(
            &ffi::NATIVE,
            server,
            options,
            Handlers {
                startup: self,
                terminated: AtomicBool::new(false),
                video: Box::new(video),
                audio: Box::new(audio),
                event: Box::new(on_event),
            },
        )
    }

    pub(super) fn begin(&self, interrupt: Interrupt) -> Result<(), Error> {
        let mut phase = self.handle.0.lock().unwrap();
        if !matches!(*phase, Phase::Pending) {
            return Err(Error::Interrupted);
        }
        *phase = Phase::AwaitStage(interrupt);
        Ok(())
    }

    // Connection.c clears ConnectionInterrupted just before platform init.
    // An earlier request must wait until the first stage callback.
    pub(super) fn stage_started(&self) {
        let mut phase = self.handle.0.lock().unwrap();
        match *phase {
            Phase::AwaitStage(interrupt) => *phase = Phase::Running(interrupt),
            Phase::Cancelled(Some(interrupt)) => {
                unsafe { interrupt() };
                *phase = Phase::Cancelled(None);
            }
            _ => {}
        }
    }
}

impl Drop for Startup {
    fn drop(&mut self) {
        self.handle.finish();
    }
}

impl InterruptHandle {
    /// Returns true only for the first cancellation requested before completion.
    /// Interruption is asynchronous. Wait for connect to return before retrying.
    pub fn interrupt(&self) -> bool {
        let mut phase = self.0.lock().unwrap();
        let deferred = match *phase {
            Phase::Pending => None,
            Phase::AwaitStage(interrupt) => Some(interrupt),
            Phase::Running(interrupt) => {
                // This native function only sets a flag. Hold the phase lock
                // until it returns so a stale handle can never interrupt a retry.
                unsafe { interrupt() };
                None
            }
            Phase::Cancelled(_) | Phase::Finished => return false,
        };
        *phase = Phase::Cancelled(deferred);
        true
    }

    pub(super) fn finish(&self) -> bool {
        let mut phase = self.0.lock().unwrap();
        let cancelled = matches!(*phase, Phase::Cancelled(_));
        *phase = Phase::Finished;
        cancelled
    }
}

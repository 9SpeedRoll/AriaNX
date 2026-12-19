//! Dedicated owner for Moonlight. Keep all calls, including stop, on this
//! thread. GPU work and HID sampling stay on the application thread.
use crate::{
    control::{Connected, Result, Transport},
    launch::Launch,
    pair::Cancellation,
};
use artemis_host::App;
use artemis_settings::Profile;
use artemis_stream::{AudioRenderer, Event, Input, InterruptHandle, Startup, VideoRenderer};
use std::sync::{mpsc, Arc, OnceLock};
use std::thread::{Builder, JoinHandle};

pub struct Request {
    pub app: App,
    pub profile: Profile,
    pub encrypted: bool,
    pub screen: (i32, i32),
    pub controllers: usize,
}

pub enum Command {
    Input(Input),
    Text(String),
    Server(u8),
}

pub struct Connection {
    cancel: Cancellation,
    interrupt: InterruptHandle,
    commands: Option<mpsc::SyncSender<Command>>,
    events: mpsc::Receiver<Event>,
    ready: Arc<OnceLock<u32>>,
    lost: Arc<OnceLock<i32>>,
    owner: Option<JoinHandle<Result<()>>>,
}

impl Connection {
    /// The connected client holds its route for the entire RTSP session.
    pub fn start<T: Transport + Send + 'static>(
        mut client: Connected<T>,
        request: Request,
        video: impl VideoRenderer,
        audio: impl AudioRenderer,
    ) -> Result<Self> {
        let startup = Startup::new();
        let interrupt = startup.interrupt_handle();
        let cancel = Cancellation::default();
        let token = cancel.clone();
        let (tx, commands) = mpsc::sync_channel(256);
        let (report, events) = mpsc::sync_channel(64);
        // These notifications cannot be lost even if the UI is behind.
        let ready = Arc::new(OnceLock::new());
        let connected = ready.clone();
        let lost = Arc::new(OnceLock::new());
        let terminated = lost.clone();
        let owner = Builder::new().stack_size(2 * 1024 * 1024).spawn(move || {
            let launch = Launch {
                app: &request.app,
                profile: &request.profile,
                encrypted: request.encrypted,
                screen: request.screen,
                controllers: request.controllers,
            };
            let negotiated = client.negotiate(&launch, artemis_stream::launch_query(), &token)?;
            let stream = startup.connect(
                client.stream_server(&negotiated.session),
                negotiated.stream,
                video,
                audio,
                move |event| {
                    if let Event::Terminated(code) = event {
                        let _ = terminated.set(code);
                    }
                    let _ = report.try_send(event);
                },
            )?;
            let _ = connected.set(stream.host_features());
            while let Ok(command) = commands.recv() {
                let sent = match command {
                    Command::Input(input) => stream.send(input),
                    Command::Text(text) => stream.send_text(&text),
                    Command::Server(index) => {
                        if !client.info().can_send_commands()
                            || index as usize >= client.info().server_commands.len()
                        {
                            return Err("Host did not grant this command".into());
                        }
                        stream.send_server_command(index)
                    }
                };
                // Optional input extensions are negotiated independently.
                if !matches!(
                    sent,
                    Err(artemis_stream::Error::Input(artemis_stream::UNSUPPORTED))
                ) {
                    sent?;
                }
            }
            stream.stop();
            Ok(())
        })?;
        Ok(Self {
            cancel,
            interrupt,
            commands: Some(tx),
            events,
            ready,
            lost,
            owner: Some(owner),
        })
    }

    pub fn features(&self) -> Option<u32> {
        self.ready.get().copied()
    }

    pub fn terminated(&self) -> Option<i32> {
        self.lost.get().copied()
    }

    pub fn finished(&self) -> bool {
        self.owner.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }

    pub fn send(&self, command: Command) -> bool {
        self.features().is_some()
            && self.terminated().is_none()
            && self
                .commands
                .as_ref()
                .is_some_and(|tx| tx.try_send(command).is_ok())
    }

    /// Drop the only sender so the owner flushes accepted releases before stop.
    /// Cancelling startup interrupts both the control plane and RTSP handshake.
    pub fn stop(&mut self) -> Result<()> {
        self.cancel.cancel();
        self.interrupt.interrupt();
        self.commands.take();
        if let Some(owner) = self.owner.take() {
            owner
                .join()
                .map_err(|_| "Stream owner stopped unexpectedly")??;
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

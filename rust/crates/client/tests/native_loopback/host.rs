//! A scripted GameStream host on ephemeral ports. Each scope joins its
//! responder before proceeding, including when the client rejects a request.
use super::{trackpad::InputKey, Protocol};
#[path = "../support/https.rs"]
mod https;
use artemis_client::{
    connection::{Command, Connection, Request},
    control::{Connected, Endpoint},
    desktop::Desktop,
};
use artemis_host::App;
use artemis_pairing::Identity;
use artemis_stream::{AudioRenderer, Input, VideoRenderer};
use https::{accept, listen, reply, tls, tls_config};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer},
    ServerConfig,
};
use std::{
    io::{BufRead, BufReader, Read},
    net::TcpListener,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

pub struct Host {
    #[cfg(feature = "test-switch-rtsp")]
    pub fixed: Option<super::netbird::Fixed>,
    http: TcpListener,
    https: TcpListener,
    pub(super) endpoint: Endpoint,
    desktop: Desktop,
    id: String,
    client: CertificateDer<'static>,
    config: Arc<ServerConfig>,
    replacement: Arc<ServerConfig>,
}

fn get(socket: &mut impl Read, path: &str, id: &str) -> Option<InputKey> {
    let mut lines = BufReader::new(socket).lines();
    let line = lines.next().unwrap().unwrap();
    // Never print the request line or the generated input key on failure.
    let args = line
        .strip_prefix(&format!("GET /{path}?uniqueid={id}"))
        .and_then(|s| s.strip_suffix(" HTTP/1.1"))
        .expect("unexpected GameStream request");
    let key = if matches!(path, "launch" | "resume") {
        assert!(args.contains("&mode=1280x720x60&"));
        let fields = || args.split('&').filter_map(|p| p.split_once('='));
        let mut ids = fields()
            .filter(|(name, _)| *name == "appid")
            .map(|(_, id)| id);
        assert_eq!(ids.next(), (path == "launch").then_some("11"));
        assert!(ids.next().is_none());
        assert!(fields().any(|field| field == ("rikeyid", "0")));
        let (_, value) = fields().find(|(name, _)| *name == "rikey").unwrap();
        Some(InputKey::parse(value))
    } else {
        assert!(args.is_empty());
        None
    };
    while !lines.next().unwrap().unwrap().is_empty() {}
    key
}

const APP: &str = "<App><ID>11</ID><AppTitle>Loopback</AppTitle></App>";

fn request(app: &App) -> Request {
    Request {
        app: app.clone(),
        profile: Default::default(),
        encrypted: false,
        screen: (1280, 720),
        controllers: 1,
    }
}

fn rejected(client: &Connected<Desktop>, app: &App) -> Box<dyn std::error::Error + Send + Sync> {
    let (error, accepted) = failed_start(client, app);
    assert!(!accepted);
    error
}

fn failed_start(
    client: &Connected<Desktop>,
    app: &App,
) -> (Box<dyn std::error::Error + Send + Sync>, bool) {
    let probe = super::media::Probe::default();
    let mut owner =
        Connection::start(client.clone(), request(app), probe.clone(), probe.clone()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !owner.finished() {
        assert!(
            Instant::now() < deadline,
            "failed negotiation did not finish"
        );
        thread::sleep(Duration::from_millis(2));
    }
    let error = owner.stop().unwrap_err();
    let accepted = owner.host_accepted();
    assert!(owner.features().is_none() && owner.events().next().is_none());
    assert!(owner.server_info().is_none());
    assert!(!owner.send(Command::Input(Input::MouseMove(1, 1))));
    owner.stop().unwrap();
    let seen = probe.0.lock().unwrap();
    assert!(seen.audio.is_empty() && seen.video.is_empty());
    (error, accepted)
}

#[test]
fn invalid_launch_url_keeps_verified_exit_available_only_for_a_new_app() {
    let host = Host::new();
    let protocol = Protocol::EncryptedControl;
    // Neither a failed resume of a pre-existing session nor a reply naming
    // the wrong operation should grant teardown of an existing host app.
    for (resume, ack, expected) in [
        (true, "resume", false),
        (true, "gamesession", false),
        (false, "resume", false),
        (false, "gamesession", true),
    ] {
        let (client, app, accepted) = thread::scope(|scope| {
            scope.spawn(|| {
                host.info(protocol, resume, true);
                host.info(protocol, resume, false);
                host.secure("applist", APP);
                host.secure("applist", APP);
                host.server_info(protocol, resume, false, true);
                host.secure(
                    if resume { "resume" } else { "launch" },
                    &format!(
                        "<{ack}>1</{ack}><sessionUrl0>rtsp://127.0.0.1:0/stream</sessionUrl0>"
                    ),
                );
            });
            let client = host.endpoint.connect(host.desktop.clone()).unwrap();
            let app = client.apps().unwrap().pop().unwrap();
            let (error, accepted) = failed_start(&client, &app);
            assert!(matches!(
                error.downcast_ref(),
                Some(artemis_host::Error::InvalidField(_))
            ));
            (client, app, accepted)
        });
        assert_eq!(accepted, expected, "resume={resume}, ack={ack}");
        if accepted {
            // Follow media::play's exit path after joining the failed worker.
            let mut running = client.after_stream_started(&app).unwrap();
            thread::scope(|scope| {
                scope.spawn(|| {
                    host.secure("applist", &APP.replace("Loopback", "Reassigned"));
                    host.secure("applist", APP);
                    host.info(protocol, false, false);
                    host.secure("applist", APP);
                    host.info(protocol, true, false);
                    host.secure("cancel", "<cancel>1</cancel>");
                });
                assert!(running.cancel_on_exit(&app).is_err());
                assert!(running.cancel_on_exit(&app).is_err());
                running.cancel_on_exit(&app).unwrap();
                assert_eq!(running.info().current_game, 0);
            });
        }
    }
}

impl Host {
    #[cfg(feature = "test-switch-rtsp")]
    pub fn https_port(&self) -> u16 {
        self.https.local_addr().unwrap().port()
    }

    pub fn new() -> Self {
        let http = listen();
        let endpoint = Endpoint::direct(http.local_addr().unwrap().to_string().parse().unwrap());
        let server = Identity::generate().unwrap();
        let identity = Identity::generate().unwrap();
        let pin = CertificateDer::from_pem_slice(server.cert_pem()).unwrap();
        let desktop = Desktop::paired(identity.cert_pem(), identity.key_pem(), &pin).unwrap();
        let client = CertificateDer::from_pem_slice(identity.cert_pem()).unwrap();
        Self {
            http,
            https: listen(),
            #[cfg(feature = "test-switch-rtsp")]
            fixed: None,
            endpoint,
            desktop,
            id: https::client_id(identity.cert_pem()),
            config: tls_config(&server, &client),
            replacement: tls_config(&Identity::generate().unwrap(), &client),
            client,
        }
    }

    fn secure(&self, path: &str, body: &str) {
        self.respond(path, body);
    }

    fn respond(&self, path: &str, body: &str) -> Option<InputKey> {
        let mut stream = tls(&self.https, &self.config);
        let key = get(&mut stream, path, &self.id);
        assert_eq!(
            stream.conn.peer_certificates().unwrap(),
            std::slice::from_ref(&self.client)
        );
        reply(&mut stream, body);
        key
    }

    fn info(&self, protocol: Protocol, active: bool, discovery: bool) {
        self.server_info(protocol, active, discovery, false);
    }

    fn server_info(&self, protocol: Protocol, active: bool, discovery: bool, launching: bool) {
        let port = self.https.local_addr().unwrap().port();
        let version = match protocol {
            Protocol::EncryptedControl => "7.1.431",
            Protocol::SeparateInput => "7.1.410",
        };
        let (game, state) = if active { (11, "BUSY") } else { (0, "FREE") };
        // Run the older host through the legacy H.264 fallback, including
        // the nonzero SCM requirement inside the real RTSP implementation.
        let codecs = if protocol == Protocol::SeparateInput {
            0
        } else {
            197377
        };
        // Simulate a host changing its command list between browsing and
        // final authenticated launch, then revoking command access on resume.
        let (name, grants) = match (launching, active) {
            (false, _) => ("Loopback", ""),
            (true, false) => (
                "Launching",
                "<Permission>0x100000</Permission><ServerCommand>Restart host</ServerCommand>",
            ),
            (true, true) => (
                "Resuming",
                "<Permission>0</Permission><ServerCommand>Restart host</ServerCommand>",
            ),
        };
        let body = format!("<hostname>{name}</hostname>{grants}<appversion>{version}.-1</appversion>\
            <GsVersion>{version}.0</GsVersion><GfeVersion>3.23.0.74</GfeVersion>\
            <PairStatus>{}</PairStatus><currentgame>{game}</currentgame>\
            <state>SUNSHINE_SERVER_{state}</state><ServerCodecModeSupport>{codecs}</ServerCodecModeSupport>\
            <HttpsPort>{port}</HttpsPort>", u8::from(!discovery));
        if discovery {
            let mut socket = accept(&self.http);
            get(&mut socket, "serverinfo", "0123456789ABCDEF");
            reply(&mut socket, &body);
        } else {
            self.secure("serverinfo", &body);
        }
    }

    pub fn start(
        &self,
        endpoint: Endpoint,
        protocol: Protocol,
        port: u16,
        video: impl VideoRenderer,
        audio: impl AudioRenderer,
    ) -> (Connection, Connected<Desktop>, App, InputKey) {
        // The abrupt first disconnect leaves game 11 running for the second session.
        let resume = protocol == Protocol::SeparateInput;
        thread::scope(|scope| {
            let responder = scope.spawn(|| {
                self.info(protocol, false, true);
                // The UI only has the original, idle server snapshot when
                // rebuilding playback after decoder recovery.
                self.info(protocol, false, false);
                self.secure("applist", APP);
                if !resume {
                    self.secure("applist", APP);
                    let mut rotated = tls(&self.https, &self.replacement);
                    assert!(rotated.read(&mut [0; 1]).is_err());
                    assert!(rotated.conn.peer_certificates().is_none());
                    self.secure("applist", APP);
                    self.info(protocol, false, false);
                    self.secure("launch", "<gamesession>0</gamesession>");
                }
                self.secure("applist", APP);
                self.server_info(protocol, resume, false, true);
                let (path, ack) = if resume {
                    ("resume", "resume")
                } else {
                    ("launch", "gamesession")
                };
                self.respond(
                    path,
                    &format!("<{ack}>1</{ack}><sessionUrl0>rtsp://127.0.0.1:{port}</sessionUrl0>"),
                )
                .expect("missing input key")
            });
            let client = endpoint.connect(self.desktop.clone()).unwrap();
            assert!(client.info().paired);
            assert_eq!(client.info().current_game, 0);
            let apps = client.apps().unwrap();
            assert_eq!(apps.len(), 1);
            let app = apps.into_iter().next().unwrap();
            assert_eq!(app.id, 11);
            if !resume {
                assert_eq!(
                    rejected(&client, &app).downcast_ref(),
                    Some(&artemis_transport::Error::CertificateRejected)
                );
                assert_eq!(
                    rejected(&client, &app).downcast_ref(),
                    Some(&artemis_host::Error::Rejected(
                        "Host refused to start or resume the app"
                    ))
                );
            }
            let client = if resume {
                client.after_stream_started(&app).unwrap()
            } else {
                client
            };
            let mut request = request(&app);
            // Change the encoder range when rebuilding the stream for resume.
            request.profile.force_full_range_video = resume;
            let owner = Connection::start(client.clone(), request, video, audio).unwrap();
            (owner, client, app, responder.join().unwrap())
        })
    }

    pub fn remove_app(&self, client: &Connected<Desktop>) {
        thread::scope(|scope| {
            scope.spawn(|| self.secure("applist", ""));
            assert!(client.apps().unwrap().is_empty());
        });
    }

    pub fn finish(&self, mut client: Connected<Desktop>, app: &App) {
        thread::scope(|scope| {
            scope.spawn(|| {
                self.secure("applist", "");
                self.secure("applist", "");
                // Only restoring the confirmed selection permits a host quit.
                self.secure("applist", APP);
                self.info(Protocol::SeparateInput, true, false);
                self.secure("cancel", "<cancel>1</cancel>");
                self.info(Protocol::SeparateInput, false, true);
                self.info(Protocol::SeparateInput, false, false);
                self.secure("applist", "");
            });
            assert_eq!(
                rejected(&client, app).to_string(),
                "Application removed. Refresh and try again."
            );
            assert_eq!(client.info().current_game, 11);
            assert_eq!(
                client.cancel_on_exit(app).unwrap_err().to_string(),
                "Application changed before exit"
            );
            assert_eq!(client.info().current_game, 11);
            client.cancel_on_exit(app).unwrap();
            assert_eq!(client.info().current_game, 0);
            let refreshed = self.endpoint.connect(self.desktop.clone()).unwrap();
            assert_eq!(refreshed.info().current_game, 0);
            assert!(refreshed.apps().unwrap().is_empty());
        });
    }
}

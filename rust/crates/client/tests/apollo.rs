//! Exercise disk settings, authenticated revalidation, wire requests and native
//! stream parameters together. No live server or display changes.
use artemis_client::{
    control::{Endpoint, Result, Transport},
    launch::{Launch, Negotiated},
};
use artemis_host::{App, Request, APOLLO_REMOTE_INPUT_UUID};
use artemis_settings::{ProfileStore, Settings};
use std::{cell::RefCell, fs};

const INFO: &str = include_str!("../../host/tests/server.xml");
const UUID: &str = "abcd-1234";

struct Host<'a> {
    uuid: &'a str,
    fresh: &'a str,
    commands: &'a RefCell<Vec<String>>,
    resume: bool,
}

impl Transport for Host<'_> {
    fn send(&self, _: &str, req: &Request) -> Result<Vec<u8>> {
        let path = req.path.trim_start_matches('/').split('?').next().unwrap();
        let response = match path {
            "serverinfo" => {
                let mut info = INFO.replace("7.1.431.0", "Apollo");
                if self.resume {
                    info = info.replace("0</currentgame>", "9</currentgame>");
                }
                let caps = if self.commands.borrow().is_empty() {
                    READY
                } else {
                    self.fresh
                };
                info.replace("</root>", &format!("{caps}</root>"))
            }
            "applist" => {
                assert!(req.https);
                self.commands.borrow_mut().push("apps".into());
                format!(
                    r#"<root status_code="200"><App><ID>9</ID><AppTitle>Game</AppTitle><UUID>{}</UUID></App></root>"#,
                    self.uuid
                )
            }
            "launch" | "resume" => {
                assert!(req.https);
                assert_eq!(path, if self.resume { "resume" } else { "launch" });
                self.commands.borrow_mut().push(req.path.clone());
                r#"<root status_code="200"><gamesession>1</gamesession></root>"#.into()
            }
            _ => panic!("unexpected host action"),
        };
        Ok(response.into_bytes())
    }
}

const READY: &str = "<VirtualDisplayCapable>true</VirtualDisplayCapable><VirtualDisplayDriverReady>1</VirtualDisplayDriverReady>";

fn negotiate(host: Host<'_>, refresh: i32, tag: &str) -> Result<Negotiated> {
    let home = std::env::temp_dir().join(format!(
        "artemis-apollo-launch-{tag}-{}",
        std::process::id()
    ));
    fs::create_dir(&home)?;
    let file = home.join("artemis_apollo_hosts.json");
    fs::write(
        &file,
        r#"{"schema_version":2,"hosts":{"00:01:02:03:04:05":{"target":"portrait-handheld","scale_factor":75,"refresh_rate":90}}}"#,
    )?;
    let mut settings = Settings::load(&home)?;
    fs::remove_file(file)?;
    fs::remove_dir(home)?;
    settings.stream.client_refresh_rate_x100 = refresh;
    let profile = settings.effective_profile(&ProfileStore::default(), "pc");
    let app = App {
        id: 9,
        name: "Game".into(),
        uuid: host.uuid.into(),
        server_order: 0,
    };
    let launch = Launch {
        app: &app,
        profile: &profile,
        screen: (1920, 1080),
        controllers: 1,
        encrypted: false,
    };
    let mut client = Endpoint::direct("pc".parse()?).connect(host)?;
    client.negotiate(&launch, "", &Default::default())
}

#[test]
fn saved_target_controls_launch_and_resume_without_mutating_the_host() {
    for (resume, refresh, mode, rate) in [(false, 0, "90", 9000), (true, 5994, "59940", 5994)] {
        let commands = RefCell::new(Vec::new());
        let session = negotiate(
            Host {
                uuid: UUID,
                fresh: READY,
                commands: &commands,
                resume,
            },
            refresh,
            "display",
        )
        .unwrap();
        let opts = session.stream;
        assert_eq!(
            (opts.width, opts.height, opts.fps, opts.refresh_rate_x100),
            (720, 1280, 90, rate)
        );
        let requests = commands.borrow();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].contains(&format!("&mode=720x1280x{mode}&")));
        assert!(requests[1].ends_with(
            "&virtualDisplay=1&appuuid=abcd-1234&resolution=720x1280&refreshRate=90&scaleFactor=75"
        ));
    }
}

#[test]
fn input_only_omits_the_display_request_but_keeps_the_legacy_metadata() {
    let commands = RefCell::new(Vec::new());
    let session = negotiate(
        Host {
            uuid: APOLLO_REMOTE_INPUT_UUID,
            fresh: "",
            commands: &commands,
            resume: false,
        },
        0,
        "input",
    )
    .unwrap();
    let opts = session.stream;
    assert_eq!((opts.width, opts.height, opts.fps), (1280, 720, 60));
    let requests = commands.borrow();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].contains("virtualDisplay="));
    assert!(requests[1].ends_with(&format!(
        "&appuuid={APOLLO_REMOTE_INPUT_UUID}&resolution=720x1280&refreshRate=90&scaleFactor=75"
    )));
}

#[test]
fn lost_capability_or_unready_driver_stops_before_sending_a_session_command() {
    for fresh in ["", "<VirtualDisplayCapable>1</VirtualDisplayCapable>"] {
        let commands = RefCell::new(Vec::new());
        let result = negotiate(
            Host {
                uuid: UUID,
                fresh,
                commands: &commands,
                resume: true,
            },
            0,
            "missing",
        );
        assert!(result.is_err());
        assert_eq!(commands.into_inner(), ["apps"]);
    }
}

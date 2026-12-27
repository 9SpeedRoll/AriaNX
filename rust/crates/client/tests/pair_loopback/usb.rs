//! Share one OS loopback stack between the real Aria Link relay and
//! the real Switch-facing Rust entry points. The cable and host are simulated.
use super::*;
use aria_usb_link::{Host, Link, MAX};
use artemis_client::{credentials, hosts::Library};
use rustls::pki_types::pem::PemObject;
use std::{
    fs,
    net::{Ipv4Addr, UdpSocket},
    sync::mpsc,
    thread,
    time::Duration,
};

unsafe extern "C" {
    fn artemis_link_exchange(bytes: *const u8, len: usize, reply: *mut u8) -> usize;
    fn artemis_link_reset();
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        // SAFETY: the scoped relay worker has stopped by now.
        unsafe { artemis_link_reset() }
    }
}

const APPS: &str = "<App><ID>17</ID><AppTitle>USB Desktop</AppTitle></App>";
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const TIMEOUT: Duration = Duration::from_secs(4);

struct Mock {
    http: TcpListener,
    https: TcpListener,
    rtsp: TcpListener,
    video: UdpSocket,
    control: UdpSocket,
    base: u16,
}

fn host_ports() -> Mock {
    for _ in 0..64 {
        let http = listen();
        let base = http.local_addr().unwrap().port();
        if !(1029..=65514).contains(&base) {
            continue;
        }
        if let (Ok(https), Ok(rtsp), Ok(video), Ok(control)) = (
            TcpListener::bind((LOCAL, base - 5)),
            TcpListener::bind((LOCAL, base + 21)),
            UdpSocket::bind((LOCAL, base + 9)),
            UdpSocket::bind((LOCAL, base + 10)),
        ) {
            https.set_nonblocking(true).unwrap();
            rtsp.set_nonblocking(true).unwrap();
            for socket in [&video, &control] {
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            }
            return Mock {
                http,
                https,
                rtsp,
                video,
                control,
                base,
            };
        }
    }
    panic!("cannot bind mock host with GameStream port offsets")
}

// This is a transport check after negotiate(), not a decoder or native
// media session. The mock host's advertised name must never reach DNS.
fn rtsp_options(listener: &TcpListener, port: u16, url: &str) {
    let mut client = TcpStream::connect((LOCAL, port)).unwrap();
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut server = accept(listener);
    let request = format!("OPTIONS {url} RTSP/1.0\r\nCSeq: 1\r\n\r\n");
    client.write_all(request.as_bytes()).unwrap();
    let mut data = vec![0; request.len()];
    server.read_exact(&mut data).unwrap();
    assert_eq!(data, request.as_bytes());
    let response = b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n";
    server.write_all(response).unwrap();
    let mut buffer = [0; 128];
    client.read_exact(&mut buffer[..response.len()]).unwrap();
    assert_eq!(&buffer[..response.len()], response);
}

fn video_and_control(mock: &Mock, local: u16) {
    let lane = |offset: u16| {
        let socket = UdpSocket::bind((LOCAL, 0)).unwrap();
        socket.connect((LOCAL, local + offset)).unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        socket
    };
    let video = lane(9);
    let control = lane(10);
    video.send(b"PING").unwrap();
    let mut data = [0; 1500];
    let (n, peer) = mock.video.recv_from(&mut data).unwrap();
    assert_eq!(&data[..n], b"PING");

    let packet = |sequence: u16| {
        let mut rtp = [sequence as u8; 1200];
        rtp[..2].copy_from_slice(&[0x80, 96]);
        rtp[2..4].copy_from_slice(&sequence.to_be_bytes());
        rtp
    };
    for burst in 0..4u16 {
        for i in 0..4 {
            mock.video.send_to(&packet(burst * 4 + i), peer).unwrap();
        }
        let input = [0x55, burst as u8];
        control.send(&input).unwrap();
        let (len, addr) = mock.control.recv_from(&mut data).unwrap();
        assert_eq!(&data[..len], input);
        mock.control.send_to(b"ACK", addr).unwrap();
        let n = control.recv(&mut data).unwrap();
        assert_eq!(&data[..n], b"ACK");
        for i in 0..4 {
            let n = video.recv(&mut data).unwrap();
            assert_eq!(&data[..n], packet(burst * 4 + i));
        }
    }
}

fn launch(
    mock: &Mock,
    local: u16,
    config: &std::sync::Arc<rustls::ServerConfig>,
    id: &str,
    mut apps: artemis_client::hosts::Applications,
) -> artemis_client::control::Connected<artemis_client::desktop::Desktop> {
    let port = local + 21;
    let negotiated = thread::scope(|s| {
        let client = s.spawn(|| {
            let launch = artemis_client::launch::Launch {
                app: &apps.apps[0],
                profile: &artemis_settings::Profile::default(),
                screen: (1280, 720),
                controllers: 1,
                encrypted: true,
            };
            apps.host
                .negotiate(&launch, "", &Cancellation::default())
                .unwrap()
        });
        let mut list = tls(&mock.https, config);
        request(&mut list, "applist", id);
        reply(&mut list, APPS);
        drop(list);
        info(&mut tls(&mock.https, config), local - 5, true, id);
        let mut launch = tls(&mock.https, config);
        let fields = request(&mut launch, "launch", id);
        assert!(fields.contains("&appid=17&mode=1280x720x60&"));
        let url = format!("rtsp://fixture.invalid:{port}/stream");
        let body = format!("<gamesession>1</gamesession><sessionUrl0>{url}</sessionUrl0>");
        reply(&mut launch, &body);
        client.join().unwrap()
    });
    assert_eq!(negotiated.session.remote_rtsp_port, port);
    let endpoint = apps.host.stream_server(&negotiated.session);
    assert_eq!(endpoint.address, "127.0.0.1");
    let url = endpoint.session_url.unwrap();
    assert_eq!(url, format!("rtsp://127.0.0.1:{port}/stream"));
    rtsp_options(&mock.rtsp, port, url);
    video_and_control(mock, local);
    apps.host
}

fn transfer(pc: &mut Host, base: u16) -> bool {
    let mut down = [0; MAX];
    let mut up = [0; MAX];
    let len = pc.send(&mut down).unwrap();
    // The two ends normally have distinct 127.0.0.1 stacks. Change only
    // the base-port field across the cable, preserving the offsets, payload,
    // session ID, sequence number and authentication traffic.
    let original = [down[28], down[29]];
    down[28..30].copy_from_slice(&base.to_le_bytes());
    // SAFETY: len is the initialized frame length. The independent reply
    // buffer is MAX bytes long and lives until this synchronous call returns.
    let n = unsafe { artemis_link_exchange(down.as_ptr(), len, up.as_mut_ptr()) };
    if n == 0 {
        return false;
    }
    assert_eq!(&up[28..30], base.to_le_bytes());
    up[28..30].copy_from_slice(&original);
    pc.receive(&up[..n]).unwrap();
    true
}

fn start(link: Link) -> (Host, u16) {
    // The simulated Switch also needs its two other TCP and six UDP ports.
    for _ in 0..64 {
        let base = listen().local_addr().unwrap().port();
        if !(1029..=65514).contains(&base) {
            continue;
        }
        let mut pc = Host::new(link).unwrap();
        if transfer(&mut pc, base) {
            return (pc, base);
        }
    }
    panic!("no local port range available for the simulated Switch")
}

fn connected<T>(mut pc: Host, base: u16, run: impl FnOnce() -> T) -> T {
    thread::scope(|s| {
        let (stop, rx) = mpsc::channel::<()>();
        s.spawn(move || {
            while matches!(
                rx.recv_timeout(Duration::from_millis(1)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                assert!(transfer(&mut pc, base));
            }
        });
        // Closing this sender also stops the pump if an assertion fails.
        let answer = run();
        drop(stop);
        answer
    })
}

// The FFI intentionally owns a single device, including in the test binary.
static CABLE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
#[ignore = "requires a running local GameStream host and ARIA_LINK_LOCAL_HTTP_PORT"]
fn read_local_host_through_usb_frames() {
    use artemis_client::{control::Endpoint, desktop::Desktop};
    let base = std::env::var("ARIA_LINK_LOCAL_HTTP_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let _cable = CABLE.lock().unwrap();
    let _reset = Reset;
    let (pc, local) = start(Link {
        base,
        nonce: 7,
        peer: 42,
    });
    connected(pc, local, || {
        // Read only public serverinfo. Both sides share the PC network stack,
        // so the returned HTTPS port belongs to the real host's range.
        let target = format!("127.0.0.1:{local}").parse().unwrap();
        let info = Endpoint::direct(target).probe(&Desktop::plain()).unwrap();
        assert_eq!(info.https_port, base - 5);
        assert!(!info.hostname.trim().is_empty());
    });
}

#[test]
fn saved_lan_tile_reuses_its_certificate_and_prefers_the_live_usb_route() {
    let _cable = CABLE.lock().unwrap();
    let _reset = Reset;
    let home = std::env::temp_dir().join(format!("aria-usb-lan-{}", std::process::id()));
    fs::create_dir(&home).unwrap();

    // Keep a listener on the original address. Even a brief LAN fallback
    // would enqueue a connection here and make the final assertion fail.
    let lan = listen();
    let address = lan.local_addr().unwrap().to_string();
    let mac = "02:11:22:33:44:55";
    let mut library = Library::open(&home).unwrap();
    library
        .remember(artemis_library::Host {
            hostname: "Fixture".into(),
            address: address.clone(),
            mac: mac.into(),
            ..Default::default()
        })
        .unwrap();
    let key = library.hosts.list()[0].credential_id();
    let dir = home.join("key").join(&key);
    let identity = credentials::load_or_create(&dir).unwrap();
    let id = https::client_id(identity.cert_pem());
    let client = CertificateDer::from_pem_slice(identity.cert_pem()).unwrap();
    let server = Identity::generate().unwrap();
    let pin = CertificateDer::from_pem_slice(server.cert_pem()).unwrap();
    credentials::save_pin(&dir, &pin).unwrap();
    let config = tls_config(&server, &client);
    let mock = host_ports();
    let link = Link {
        base: mock.base,
        nonce: 5,
        peer: 42,
    };
    let (pc, local) = start(link);
    let port = local - 5;
    let alias = artemis_remote::ports::target_key(&link.name(), Some(local));
    connected(pc, local, || {
        let mut ui = Console::with_locale(library, "en-US".into());
        ui.graphical_page();
        ui.touch(artemis_display::Action::Tab(1)).unwrap();
        wait_for(&mut ui, |u| {
            u.graphical_page()
                .rows
                .iter()
                .any(|r| r.label.contains("Aria Link"))
        });
        let row = ui
            .graphical_page()
            .rows
            .iter()
            .position(|r| r.label.contains("Aria Link"))
            .unwrap();
        ui.touch(artemis_display::Action::Activate(row)).unwrap();

        // Both replies name Fixture but omit the LAN MAC. Name alone may
        // select a saved pin for verification, never authorize a new route.
        info(&mut accept(&mock.http), port, false, ANONYMOUS);
        let mut verify = tls(&mock.https, &config);
        assert_eq!(ui.library_mut().hosts.list()[0].endpoints.len(), 1);
        info(&mut verify, port, true, &id);
        assert_eq!(
            verify.conn.peer_certificates().unwrap(),
            std::slice::from_ref(&client)
        );
        drop(verify);
        wait_for(&mut ui, |u| {
            u.library_mut().hosts.list()[0].endpoints.len() == 2
        });
        assert!(ui.pairing().is_none());
        let hosts = ui.library_mut().hosts.list();
        assert_eq!(hosts.len(), 1);
        assert_eq!(
            hosts[0].connection_addresses(),
            [address.as_str(), alias.as_str()]
        );
        assert_eq!(hosts[0].credential_id(), key);
        assert_eq!(hosts[0].mac, mac);
        assert_eq!(credentials::load_pin(&dir).unwrap(), pin.as_ref());
        assert_eq!(fs::read_dir(home.join("key")).unwrap().count(), 1);

        // Reopen the saved tile. LAN remains first in storage, so the
        // active-session preference must win before the ordinary route loop.
        drop(ui);
        let mut ui = Console::with_locale(Library::open(&home).unwrap(), "en-US".into());
        press(&mut ui, A);
        info(&mut accept(&mock.http), port, false, ANONYMOUS);
        info(&mut tls(&mock.https, &config), port, true, &id);
        let mut apps = tls(&mock.https, &config);
        request(&mut apps, "applist", &id);
        assert_eq!(
            apps.conn.peer_certificates().unwrap(),
            std::slice::from_ref(&client)
        );
        reply(&mut apps, APPS);
        drop(apps);
        wait_for(&mut ui, |u| {
            u.page().rows.iter().any(|r| r.label == "USB Desktop")
        });
        assert!(ui.pairing().is_none());
    });
    assert_eq!(
        lan.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn discovers_pairs_and_reopens_apps_over_usb_without_lan() {
    let _cable = CABLE.lock().unwrap();
    let reset = Reset;
    let home = std::env::temp_dir().join(format!("aria-usb-pair-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let mock = host_ports();
    let base = mock.base;
    let link = Link {
        base,
        nonce: 1,
        peer: 42,
    };
    let server = Identity::generate().unwrap();
    let (pc, local) = start(link);
    let port = local - 5;
    let alias = artemis_remote::ports::target_key(&link.name(), Some(local));
    let (client, id) = connected(pc, local, || {
        let mut ui = Console::with_locale(Library::open(&home).unwrap(), "en-US".into());
        // No network, manual address entry or host-specific trust is supplied.
        wait_for(&mut ui, |u| {
            u.graphical_page()
                .rows
                .iter()
                .any(|r| r.label.contains("Aria Link"))
        });
        let page = ui.graphical_page();
        let row = page
            .rows
            .iter()
            .position(|r| r.label.contains("Aria Link"))
            .unwrap();
        assert!(page.rows[row].label.contains("USB"));
        assert_eq!(page.rows[row].detail, "Direct cable");
        assert!(ui.library_mut().hosts.list().is_empty());
        ui.touch(artemis_display::Action::Activate(row)).unwrap();
        info(&mut accept(&mock.http), port, false, ANONYMOUS);
        wait_for(&mut ui, |u| u.pairing().is_some());
        let prompt = ui.graphical_page().pairing.unwrap();
        assert_eq!(prompt.host, "Aria Link (USB)");
        assert_eq!(prompt.pin.len(), 4);
        let (client, id) = exchange(&mock.http, &server, &prompt.pin);
        let mut tls = tls(&mock.https, &tls_config(&server, &client));
        assert_eq!(request(&mut tls, "pair", &id), "phrase=pairchallenge");
        assert!(ui.library_mut().hosts.list().is_empty());
        reply(&mut tls, ACK);
        drop(tls);
        wait_for(&mut ui, |u| !u.library_mut().hosts.list().is_empty());
        assert!(ui.pairing().is_none());
        (client, id)
    });
    let mut pc = Host::new(Link { nonce: 2, ..link }).unwrap();
    assert!(transfer(&mut pc, local));
    let connected_host = connected(pc, local, || {
        let library = Library::open(&home).unwrap();
        let hosts = library.hosts.list();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].preferred_address(), alias);
        let dir = home.join("key").join(hosts[0].credential_id());
        assert_eq!(
            credentials::load_pin(&dir).unwrap(),
            CertificateDer::from_pem_slice(server.cert_pem())
                .unwrap()
                .as_ref()
        );
        let target = library.target(0).unwrap();
        thread::scope(|s| {
            let config = tls_config(&server, &client);
            let worker = s.spawn(|| target.applications().unwrap());
            info(&mut accept(&mock.http), port, false, ANONYMOUS);
            info(&mut tls(&mock.https, &config), port, true, &id);
            let mut apps = tls(&mock.https, &config);
            request(&mut apps, "applist", &id);
            assert_eq!(
                apps.conn.peer_certificates().unwrap(),
                std::slice::from_ref(&client)
            );
            reply(&mut apps, APPS);
            drop(apps);
            let result = worker.join().unwrap();
            assert_eq!(result.apps.len(), 1);
            assert_eq!(result.apps[0].name, "USB Desktop");
            assert_eq!(result.host.stream_address(), "127.0.0.1");
            launch(&mock, local, &config, &id, result)
        })
    });
    // No existing connection may silently follow another cable session.
    let mut pc = Host::new(Link { nonce: 3, ..link }).unwrap();
    assert!(transfer(&mut pc, local));
    assert!(connected_host
        .apps()
        .unwrap_err()
        .to_string()
        .contains("USB session changed"));
    drop(reset);
    let library = Library::open(&home).unwrap();
    assert!(library.mesh.routes().candidates(vec![]).unwrap().is_empty());
    let err = library.target(0).unwrap().applications().err().unwrap();
    assert!(err.to_string().contains("USB host offline"));
    fs::remove_dir_all(home).unwrap();
}

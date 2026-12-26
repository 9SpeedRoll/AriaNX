//! Share one OS loopback stack between the real Aria Link relay and
//! the real Switch-facing Rust entry points. The cable and host are simulated.
use super::*;
use aria_usb_link::{Host, Link, MAX};
use artemis_client::{credentials, hosts::Library};
use rustls::pki_types::pem::PemObject;
use std::{fs, net::Ipv4Addr, sync::mpsc, thread, time::Duration};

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

fn host_ports() -> (TcpListener, TcpListener, u16) {
    for _ in 0..64 {
        let http = listen();
        let port = http.local_addr().unwrap().port();
        if !(1029..=65514).contains(&port) {
            continue;
        }
        if let Ok(https) = TcpListener::bind((Ipv4Addr::LOCALHOST, port - 5)) {
            https.set_nonblocking(true).unwrap();
            return (http, https, port);
        }
    }
    panic!("cannot bind mock host with GameStream port offsets")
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

#[test]
fn discovers_pairs_and_reopens_apps_over_usb_without_lan() {
    let reset = Reset;
    let home = std::env::temp_dir().join(format!("aria-usb-pair-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let (http, https, base) = host_ports();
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
        info(&mut accept(&http), port, false, ANONYMOUS);
        wait_for(&mut ui, |u| u.pairing().is_some());
        let prompt = ui.graphical_page().pairing.unwrap();
        assert_eq!(prompt.host, alias);
        assert_eq!(prompt.pin.len(), 4);
        let (client, id) = exchange(&http, &server, &prompt.pin);
        let mut tls = tls(&https, &tls_config(&server, &client));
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
            info(&mut accept(&http), port, false, ANONYMOUS);
            info(&mut tls(&https, &config), port, true, &id);
            let mut apps = tls(&https, &config);
            request(&mut apps, "applist", &id);
            assert_eq!(
                apps.conn.peer_certificates().unwrap(),
                std::slice::from_ref(&client)
            );
            reply(
                &mut apps,
                "<App><ID>17</ID><AppTitle>USB Desktop</AppTitle></App>",
            );
            let result = worker.join().unwrap();
            assert_eq!(result.apps.len(), 1);
            assert_eq!(result.apps[0].name, "USB Desktop");
            assert_eq!(result.host.stream_address(), "127.0.0.1");
            result.host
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

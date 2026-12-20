use artemis_host::App;
use artemis_library::*;

fn app(name: &str, id: i32) -> App {
    App {
        id,
        name: name.into(),
        uuid: format!("app-{id}"),
        server_order: id as usize,
    }
}

#[test]
fn apollo_order_and_running_app_survive_dedup_and_search() {
    let apps = [
        app("Uno", 1),
        app("  Game Name  ", 2),
        app("Other", 3),
        app("GAME\t NAME", 4),
        app("game name", 5),
    ];
    let mut host = Host::default();
    host.favorites.push(Favorite {
        id: 4,
        ..Default::default()
    });
    let page = app_page(&apps, &host, 5, true, "", 0);
    assert_eq!(
        page.visible.iter().map(|a| a.id).collect::<Vec<_>>(),
        [1, 5, 3]
    );
    assert_eq!(page.running.unwrap().uuid, "app-5");
    let page = app_page(&apps, &host, 3, false, "", 0);
    assert_eq!(
        page.visible.iter().map(|a| a.id).collect::<Vec<_>>(),
        [3, 4, 1]
    );
    let page = app_page(&apps, &host, 3, false, "  GAMe ", 1);
    assert_eq!(page.total, 1);
    assert_eq!(page.visible[0].id, 4);
    assert_eq!(page.running.unwrap().id, 3);
    assert!(!page.has_more());
}

#[test]
fn ascii_spacing_folds_only_in_title_keys_and_search_edges() {
    let apps = [
        app("Game Name", 1),
        app("GAME\x0bName", 2),
        app("Game\u{a0}Name", 3),
        app("\u{3000}Game Name", 4),
    ];
    let host = Host::default();
    let ids = |query| {
        app_page(&apps, &host, 2, true, query, 0)
            .visible
            .into_iter()
            .map(|a| a.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(" \t\r\n\x0b\x0c"), [2, 3, 4]);
    assert_eq!(ids("\x0bGame Name\t"), [1, 4]);
    assert_eq!(ids("\u{3000}Game"), [4]);
    assert_eq!(ids("Game\u{a0}"), [3]);
}

#[test]
fn pages_extend_in_place_and_respect_exact_boundaries() {
    let apps = (1..=91).map(|n| app("", n)).collect::<Vec<_>>();
    let host = Host::default();
    for (limit, count, next) in [
        (0, 25, 50),
        (25, 25, 50),
        (50, 50, 75),
        (75, 75, 91),
        (91, 91, 91),
    ] {
        let page = app_page(&apps, &host, 91, true, "", limit);
        assert_eq!((page.visible.len(), page.next_limit), (count, next));
        assert_eq!(page.has_more(), count < 91);
        assert_eq!(page.running.unwrap().id, 91);
    }
    assert!(!app_page(&apps[..25], &host, 0, false, "", 0).has_more());
    assert_eq!(
        app_page(&apps, &host, 0, false, "unknown", 25).next_limit,
        0
    );
}

use artemis_host::*;

#[test]
fn status_and_cancel_must_succeed() {
    assert_eq!(
        parse_cancel(r#"<root status_message="Already &amp; gone" status_code="404"/>"#),
        Err(Error::Host {
            code: 404,
            message: "Already & gone".into()
        })
    );
    assert_eq!(
        parse_cancel(r#"<root status_code="200"><cancel>1</cancel></root>"#),
        Ok(())
    );
    for xml in [
        r#"<root status_code="200"><cancel>0</cancel></root>"#,
        r#"<root status_code="200"/>"#,
        "<root/>",
        "invalid",
        r#"<!DOCTYPE root [<!ENTITY test "bad">]><root status_code="200">&test;</root>"#,
    ] {
        assert!(parse_cancel(xml).is_err());
    }
}

#[test]
fn ordered_apps_preserve_uuid_and_decode_text() {
    let apps = parse_app_list(
        r#"<?xml version="1.0"?>
        <root status_code="200">
            <App><AppTitle>Z &amp; <![CDATA[<A>]]></AppTitle><ID>23</ID><UUID>abc</UUID></App>
            <App><ID>1</ID><AppTitle>Desktop</AppTitle></App>
        </root>"#,
    )
    .unwrap();
    assert_eq!(
        apps,
        [
            App {
                id: 23,
                name: "Z & <A>".into(),
                uuid: "abc".into(),
                server_order: 0
            },
            App {
                id: 1,
                name: "Desktop".into(),
                uuid: String::new(),
                server_order: 1
            },
        ]
    );
    assert!(parse_app_list(r#"<root status_code="200"/>"#)
        .unwrap()
        .is_empty());
    assert!(parse_app_list(
        r#"<root status_code="200"><App><AppTitle>Ghost</AppTitle></App></root>"#
    )
    .is_err());
}

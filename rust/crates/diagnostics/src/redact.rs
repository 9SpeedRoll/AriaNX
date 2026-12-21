const SECRET_FIELDS: &[&str] = &[
    "privatekey",
    "presharedkey",
    "setupkey",
    "authkey",
    "loginkey",
    "passphrase",
    "machineprivate",
    "nodeprivate",
    "discoprivate",
    "wireguardsecret",
    "password",
    "authorization",
    "apikey",
    "accesskey",
    "secret",
    "token",
    "cookie",
    "bearer",
    "rikey",
    "pairingpin",
    "pincode",
    "clientcert",
    "servercert",
    "publickey",
    "uniqueid",
    "deviceid",
    "hostname",
    "peerid",
    "endpoint",
    "username",
    "macaddress",
    "ipaddress",
    "tskey",
    "githubpat",
];

pub(super) fn limit(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn sensitive(line: &str) -> bool {
    let normalized: String = line
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    // Legacy Switch providers logged single-label names and short peer IDs
    // in free text. Match those contexts without hiding peer counts or timing.
    if SECRET_FIELDS.iter().any(|field| normalized.contains(field))
        || (line.contains("->") && normalized.contains("resolve"))
        || [
            "gamestreamroute",
            "forpeer",
            "unknownpeer",
            "refusingroutepeer",
            "tailnetpeer",
            "logginginto",
        ]
        .iter()
        .any(|phrase| normalized.contains(phrase))
        || line.contains("://")
        || line.contains('@')
        || line.split(|c: char| !c.is_ascii_alphabetic()).any(|word| {
            [
                "pin", "psk", "passwd", "host", "ssid", "uuid", "pwd", "auth",
            ]
            .iter()
            .any(|field| word.eq_ignore_ascii_case(field))
        })
    {
        return true;
    }
    // Cover IPs, MAC addresses, DNS names and long opaque credentials,
    // including most base64 lines from a legacy PEM block.
    line.split(|c: char| !(c.is_ascii_alphanumeric() || ".:/+_-=".contains(c)))
        .any(|part| {
            part.matches(':').count() >= 2 && part.parse::<chrono::NaiveTime>().is_err()
                || part.matches('.').count() >= 3
                || part
                    .split('.')
                    .skip(1)
                    .any(|suffix| suffix.chars().take_while(char::is_ascii_alphabetic).count() >= 2)
                || part.len() >= 32
        })
}

fn redact_line(line: &str, output: &mut String) {
    if sensitive(line) {
        // Retain only known field names, never untrusted text before '='.
        if let Some((key, _)) = line.split_once('=') {
            let normalized = key.to_ascii_lowercase().replace([' ', '-', '_'], "");
            if SECRET_FIELDS.contains(&normalized.as_str()) {
                output.push_str(key);
                output.push_str("= ");
            }
        }
        output.push_str("<redacted>");
    } else {
        for c in line.chars() {
            output.push(match c {
                // Keep log text inside the Markdown code fence in a preview.
                '`' => '\'',
                c if c.is_control() => ' ',
                c => c,
            });
        }
    }
}

pub(super) fn sanitize(text: &str, bytes: usize) -> String {
    let mut output = String::new();
    // A bounded tail can start in a PEM block. Suppress its orphaned prefix.
    let mut in_pem = text
        .find("-----END ")
        .is_some_and(|end| !text[..end].contains("-----BEGIN "));
    for (index, line) in text.split('\n').enumerate() {
        if index != 0 {
            output.push('\n');
        }
        if in_pem || line.contains("-----BEGIN ") || line.contains("-----END ") {
            in_pem = !line.contains("-----END ");
            output.push_str("<redacted>");
        } else {
            redact_line(line, &mut output);
        }
        if output.len() >= bytes {
            output.truncate(limit(&output, bytes).len());
            break;
        }
    }
    output
}

#[test]
fn pc_check_events_survive_without_exposing_private_fields() {
    for event in [
        "PC check started",
        "PC check completed last_stage=saved certificate by name elapsed_ms=1234",
        "PC check failed last_stage=VPN mapping elapsed_ms=500",
        "PC check cancel requested last_stage=HTTP transport elapsed_ms=23",
        "stage=checking PC reply_lost=false cleanup_requested=false result=failed",
    ] {
        let line = format!("[INFO] [Stream] Pairing attempt 1 {event}");
        assert_eq!(sanitize(&line, 512), line);
    }
    assert_eq!(sanitize("PC check host=private", 512), "<redacted>");
}

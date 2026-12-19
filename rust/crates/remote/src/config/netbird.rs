use super::Secret;
use serde_json::Value;
use std::fmt::Write;

pub fn validate_netbird_login(server: &str, setup_key: &str) -> Result<(), &'static str> {
    if server.is_empty() {
        return Err("artemis/settings/netbird_missing_server");
    }
    if setup_key.is_empty() {
        return Err("artemis/settings/netbird_missing_setup_key");
    }
    Ok(())
}

fn field<'a>(object: &'a Value, name: &str) -> &'a str {
    object[name].as_str().unwrap_or_default()
}

// Reject line and comment delimiters before projecting JSON into INI.
fn safe(value: &str) -> Result<&str, &'static str> {
    if value.contains(['\r', '\n', '\0', '#', ';']) {
        Err("invalid_field")
    } else {
        Ok(value)
    }
}

fn optional_number(output: &mut String, obj: &Value, key: &str) {
    if let Some(n) = obj[key].as_i64() {
        writeln!(output, "{key} = {n}").unwrap();
    }
}

/// Convert only the offline static bundle. Run WireGuardConfig::validate on
/// the result before startup, including its single-peer backend restriction.
pub fn netbird_static_config(text: &str) -> Result<Secret, &'static str> {
    let root: Value = serde_json::from_str(text).map_err(|_| "invalid_json")?;
    if !root.is_object() {
        return Err("invalid_json");
    }
    let private = safe(field(&root, "PrivateKey"))?;
    let address = safe(field(&root, "Address"))?;
    let peers = root["Peers"].as_array().ok_or("missing_static_fields")?;
    if private.is_empty() || address.is_empty() || peers.is_empty() {
        return Err("missing_static_fields");
    }
    let mut output = format!("[Interface]\nPrivateKey = {private}\nAddress = {address}\n");
    optional_number(&mut output, &root, "ListenPort");
    optional_number(&mut output, &root, "MTU");
    for peer in peers {
        if !peer.is_object() {
            return Err("invalid_peer");
        }
        let public = safe(field(peer, "PublicKey"))?;
        let endpoint = safe(field(peer, "Endpoint"))?;
        if public.trim().is_empty() || endpoint.trim().is_empty() {
            return Err("missing_peer_fields");
        }
        let allowed = match peer.get("AllowedIPs").ok_or("missing_peer_fields")? {
            Value::String(s) => safe(s)?.to_owned(),
            Value::Array(items) if !items.is_empty() => items
                .iter()
                .map(|v| safe(v.as_str().ok_or("invalid_allowed_ips")?))
                .collect::<Result<Vec<_>, _>>()?
                .join(", "),
            _ => return Err("invalid_allowed_ips"),
        };
        if !super::wireguard::valid_ip_list(&allowed) {
            return Err("invalid_allowed_ips");
        }
        writeln!(
            output,
            "\n[Peer]\nPublicKey = {public}\nEndpoint = {endpoint}\nAllowedIPs = {allowed}"
        )
        .unwrap();
        let psk = safe(field(peer, "PresharedKey"))?;
        if !psk.is_empty() {
            writeln!(output, "PresharedKey = {psk}").unwrap();
        }
        optional_number(&mut output, peer, "PersistentKeepalive");
    }
    Ok(Secret::new(output))
}

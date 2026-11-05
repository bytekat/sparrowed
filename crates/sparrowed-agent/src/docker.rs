//! A deliberately tiny Docker Engine API client over the local Unix socket.
//!
//! Requests use HTTP/1.0 so dockerd answers without chunked encoding and
//! closes the connection at the end of the body; streaming endpoints
//! (`/events`) then deliver one JSON document per line.

use std::collections::BTreeMap;

use serde::Deserialize;
use sparrowed_proto::control::{PortAction, PortEvent, PortProto};

pub const DOCKER_SOCK: &str = "/var/run/docker.sock";

/// Build an HTTP/1.0 GET request.
pub fn get_request(path: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.0\r\nHost: docker\r\nUser-Agent: sparrowed-agent\r\n\r\n")
        .into_bytes()
}

/// Split a raw response into (status code, body). Returns `None` until the
/// header is complete.
pub fn split_response(raw: &[u8]) -> Option<(u16, &[u8])> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).ok()?;
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some((status, &raw[end + 4..]))
}

#[derive(Debug, Deserialize)]
struct PortBinding {
    #[serde(rename = "HostIp", default)]
    host_ip: String,
    #[serde(rename = "HostPort", default)]
    host_port: String,
}

#[derive(Debug, Deserialize)]
struct NetworkSettings {
    #[serde(rename = "Ports", default)]
    ports: Option<BTreeMap<String, Option<Vec<PortBinding>>>>,
}

#[derive(Debug, Deserialize)]
struct Inspect {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "NetworkSettings")]
    network: Option<NetworkSettings>,
}

/// Published ports of a container from `GET /containers/{id}/json`.
/// IPv6 bindings (`::`) are folded into their IPv4 twin: the host side always
/// forwards one port number once.
pub fn published_ports(inspect_json: &[u8]) -> Result<Vec<PortEvent>, serde_json::Error> {
    let c: Inspect = serde_json::from_slice(inspect_json)?;
    let mut out: Vec<PortEvent> = Vec::new();
    let Some(ports) = c.network.and_then(|n| n.ports) else {
        return Ok(out);
    };
    for (key, bindings) in ports {
        let proto = match key.rsplit('/').next() {
            Some("tcp") => PortProto::Tcp,
            Some("udp") => PortProto::Udp,
            _ => continue, // sctp is not forwarded
        };
        for b in bindings.unwrap_or_default() {
            let Ok(port) = b.host_port.parse::<u16>() else {
                continue;
            };
            if out.iter().any(|e| e.port == port && e.proto == proto) {
                continue;
            }
            out.push(PortEvent {
                action: PortAction::Add,
                proto,
                port,
                requested_host_ip: b.host_ip.clone(),
                container_id: c.id.clone(),
                container_name: c.name.trim_start_matches('/').to_string(),
            });
        }
    }
    out.sort_by_key(|e| (e.port, e.proto));
    Ok(out)
}

#[derive(Debug, Deserialize)]
pub struct EventMsg {
    #[serde(rename = "Type", default)]
    pub kind: String,
    #[serde(rename = "Action", default)]
    pub action: String,
    #[serde(rename = "Actor")]
    pub actor: Option<Actor>,
}

#[derive(Debug, Deserialize)]
pub struct Actor {
    #[serde(rename = "ID", default)]
    pub id: String,
}

/// Container IDs from `GET /containers/json` (running containers).
pub fn running_ids(list_json: &[u8]) -> Result<Vec<String>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Item {
        #[serde(rename = "Id")]
        id: String,
    }
    let items: Vec<Item> = serde_json::from_slice(list_json)?;
    Ok(items.into_iter().map(|i| i.id).collect())
}

/// `Architecture` of `GET /images/{name}/json`.
pub fn image_arch(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct I {
        #[serde(rename = "Architecture")]
        arch: String,
    }
    serde_json::from_slice::<I>(body).ok().map(|i| i.arch)
}

/// Percent-encode a path segment (image references contain `/` and `:`).
pub fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `Version` field from `GET /version`.
pub fn version_of(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct V {
        #[serde(rename = "Version")]
        version: String,
    }
    serde_json::from_slice::<V>(body).ok().map(|v| v.version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_response() {
        let raw = b"HTTP/1.0 200 OK\r\nApi-Version: 1.56\r\n\r\nOK";
        assert_eq!(split_response(raw), Some((200, &b"OK"[..])));
        assert_eq!(split_response(b"HTTP/1.0 200 OK\r\n"), None);
    }

    #[test]
    fn extracts_published_ports() {
        let j = br#"{"Id":"abc123","Name":"/web-1","NetworkSettings":{"Ports":{
            "80/tcp":[{"HostIp":"0.0.0.0","HostPort":"8080"},{"HostIp":"::","HostPort":"8080"}],
            "53/udp":[{"HostIp":"127.0.0.1","HostPort":"5353"}],
            "443/tcp":null,
            "9/sctp":[{"HostIp":"0.0.0.0","HostPort":"9"}]}}}"#;
        let p = published_ports(j).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].port, 5353);
        assert_eq!(p[0].proto, PortProto::Udp);
        assert_eq!(p[1].port, 8080);
        assert_eq!(p[1].container_name, "web-1");
        assert_eq!(p[1].requested_host_ip, "0.0.0.0");
        let none = br#"{"Id":"x","Name":"/y","NetworkSettings":{"Ports":{}}}"#;
        assert!(published_ports(none).unwrap().is_empty());
    }

    #[test]
    fn parses_events_and_lists() {
        let e: EventMsg = serde_json::from_str(
            r#"{"Type":"container","Action":"start","Actor":{"ID":"abc","Attributes":{}},"time":1}"#,
        )
        .unwrap();
        assert_eq!(e.kind, "container");
        assert_eq!(e.actor.unwrap().id, "abc");
        assert_eq!(
            running_ids(br#"[{"Id":"a"},{"Id":"b","Names":["/x"]}]"#).unwrap(),
            vec!["a", "b"]
        );
        assert_eq!(
            version_of(br#"{"Version":"29.9.3","ApiVersion":"1.56"}"#).as_deref(),
            Some("29.9.3")
        );
        assert_eq!(
            image_arch(br#"{"Id":"sha256:x","Architecture":"amd64","Os":"linux"}"#).as_deref(),
            Some("amd64")
        );
        assert_eq!(
            encode_segment("library/alpine:3.24"),
            "library%2Falpine%3A3.24"
        );
    }
}

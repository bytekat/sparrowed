//! Host <-> guest control channel.
//!
//! Framing: one JSON object per line (`\n`-terminated), UTF-8, at most
//! [`MAX_LINE`] bytes. The host sends [`Request`]s; the agent answers each with
//! a [`Response`] carrying the same `id`, and may push [`Event`]s at any time.
//! Everything the agent writes is a [`GuestMessage`].

use serde::{Deserialize, Serialize};

/// Upper bound for one control line; longer lines are a protocol error.
pub const MAX_LINE: usize = 1024 * 1024;

/// A request from the host to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub call: Call,
}

/// The RPC methods the agent implements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    /// Version handshake. Carries the host clock so the guest (which has no
    /// RTC) gets a sane time before anything else happens.
    Hello {
        host_version: String,
        protocol: u32,
        unix_nanos: i64,
    },
    /// Step the guest clock if it drifted more than `max_drift_ms`.
    SetTime { unix_nanos: i64, max_drift_ms: u64 },
    /// Resource usage snapshot.
    Stats,
    /// Discard unused blocks on the data disk.
    Fstrim,
    /// Flush, stop Docker and power off.
    Shutdown,
}

/// Anything the agent writes on the control channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GuestMessage {
    Response(Response),
    Event(EventEnvelope),
}

/// Reply to one [`Request`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Result(Reply),
    Error(String),
}

/// Successful replies, tagged by kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    Hello(HelloReply),
    SetTime { stepped: bool, drift_ms: i64 },
    Stats(Stats),
    Fstrim { trimmed_bytes: u64 },
    Ack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloReply {
    pub agent_version: String,
    pub protocol: u32,
    pub kernel: String,
    /// Milliseconds since guest kernel start when the agent answered.
    pub uptime_ms: u64,
    /// Whether Docker already answered `/_ping`.
    pub docker_ready: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub mem_total_kib: u64,
    pub mem_available_kib: u64,
    pub swap_total_kib: u64,
    pub swap_free_kib: u64,
    pub load1: f64,
    pub data_disk_total_bytes: u64,
    pub data_disk_used_bytes: u64,
    pub uptime_ms: u64,
    pub running_containers: u32,
    /// Cumulative busy and total CPU time over all guest CPUs, in clock
    /// ticks, from the first line of `/proc/stat`. The daemon turns two
    /// samples into `cpu_percent`. Zero from guests older than this field.
    #[serde(default)]
    pub cpu_busy_ticks: u64,
    #[serde(default)]
    pub cpu_total_ticks: u64,
    /// Share of all guest CPUs in use since the previous sample, 0 to 100.
    /// Filled in by the daemon; `None` until it has two samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
}

impl Stats {
    /// CPU use between two samples of the same guest boot, 0 to 100.
    /// `None` when the counters are missing (older guest), did not advance,
    /// or went backwards (the guest rebooted).
    pub fn cpu_percent_since(&self, prev: &Stats) -> Option<f64> {
        let total = self.cpu_total_ticks.checked_sub(prev.cpu_total_ticks)?;
        let busy = self.cpu_busy_ticks.checked_sub(prev.cpu_busy_ticks)?;
        if total == 0 || prev.cpu_total_ticks == 0 {
            return None;
        }
        Some((busy as f64 * 100.0 / total as f64).clamp(0.0, 100.0))
    }

    /// Guest memory in use (total minus available), in KiB.
    pub fn mem_used_kib(&self) -> u64 {
        self.mem_total_kib.saturating_sub(self.mem_available_kib)
    }
}

/// Unsolicited notification from the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// Docker answered `/_ping`; the engine is usable.
    Ready {
        docker_version: String,
        /// Milliseconds since guest kernel start.
        uptime_ms: u64,
    },
    /// A container published (or stopped publishing) a port.
    Port(PortEvent),
    /// The complete set of published ports right now. Sent after `hello` and
    /// whenever incremental events may have been lost; the host reconciles
    /// its forwards against it (adds missing, removes stale).
    PortSnapshot { ports: Vec<PortEvent> },
    /// The agent lost contact with dockerd.
    DockerDown { reason: String },
    /// An image for another architecture (e.g. linux/amd64) was pulled; it
    /// runs through Rosetta, more slowly than a native arm64 image.
    ForeignImage { image: String, arch: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortProto {
    Tcp,
    Udp,
}

impl std::fmt::Display for PortProto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PortProto::Tcp => "tcp",
            PortProto::Udp => "udp",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortAction {
    Add,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortEvent {
    pub action: PortAction,
    pub proto: PortProto,
    /// Port on the guest's `eth0` address that the host should forward to.
    pub port: u16,
    /// Host IP the user asked for in `-p` (informational; the host decides).
    pub requested_host_ip: String,
    pub container_id: String,
    pub container_name: String,
}

/// Errors from the line codec.
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("control line exceeds {MAX_LINE} bytes")]
    TooLong,
    #[error("invalid control message: {0}")]
    Json(#[from] serde_json::Error),
}

/// Encode one message as a `\n`-terminated JSON line.
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, CodecError> {
    let mut line = serde_json::to_vec(msg)?;
    if line.len() >= MAX_LINE {
        return Err(CodecError::TooLong);
    }
    line.push(b'\n');
    Ok(line)
}

/// Decode one line (with or without the trailing newline).
pub fn decode<'a, T: Deserialize<'a>>(line: &'a [u8]) -> Result<T, CodecError> {
    if line.len() > MAX_LINE {
        return Err(CodecError::TooLong);
    }
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    Ok(serde_json::from_slice(line)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wire_format_is_stable() {
        let req = Request {
            id: 7,
            call: Call::SetTime {
                unix_nanos: 1_700_000_000_000_000_000,
                max_drift_ms: 1000,
            },
        };
        let line = encode(&req).unwrap();
        assert_eq!(
            std::str::from_utf8(&line).unwrap(),
            "{\"id\":7,\"method\":\"set_time\",\"params\":{\"unix_nanos\":1700000000000000000,\"max_drift_ms\":1000}}\n"
        );
        let back: Request = decode(&line).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn unit_methods_roundtrip() {
        for call in [Call::Stats, Call::Fstrim, Call::Shutdown] {
            let req = Request { id: 1, call };
            let back: Request = decode(&encode(&req).unwrap()).unwrap();
            assert_eq!(back, req);
        }
    }

    #[test]
    fn guest_messages_are_distinguishable() {
        let resp = GuestMessage::Response(Response {
            id: 1,
            outcome: Outcome::Result(Reply::Hello(HelloReply {
                agent_version: "0.1.0".into(),
                protocol: 1,
                kernel: "6.18.0-virt".into(),
                uptime_ms: 400,
                docker_ready: false,
            })),
        });
        let ev = GuestMessage::Event(EventEnvelope {
            event: Event::Ready {
                docker_version: "29.0.0".into(),
                uptime_ms: 1200,
            },
        });
        let err = GuestMessage::Response(Response {
            id: 2,
            outcome: Outcome::Error("nope".into()),
        });
        for m in [resp, ev, err] {
            let line = encode(&m).unwrap();
            let back: GuestMessage = decode(&line).unwrap();
            assert_eq!(back, m, "{}", String::from_utf8_lossy(&line));
        }
    }

    #[test]
    fn port_event_roundtrip() {
        let m = GuestMessage::Event(EventEnvelope {
            event: Event::Port(PortEvent {
                action: PortAction::Add,
                proto: PortProto::Udp,
                port: 5353,
                requested_host_ip: "0.0.0.0".into(),
                container_id: "abc".into(),
                container_name: "web".into(),
            }),
        });
        let line = encode(&m).unwrap();
        assert!(String::from_utf8_lossy(&line).contains("\"event\":\"port\""));
        assert_eq!(decode::<GuestMessage>(&line).unwrap(), m);
    }

    #[test]
    fn rejects_oversized_and_garbage_lines() {
        let big = vec![b'a'; MAX_LINE + 1];
        assert!(matches!(decode::<Request>(&big), Err(CodecError::TooLong)));
        assert!(matches!(
            decode::<Request>(b"{\"id\":1,\"method\":\"rm_rf\"}"),
            Err(CodecError::Json(_))
        ));
        assert!(decode::<Request>(b"not json").is_err());
    }
    #[test]
    fn cpu_percent_from_two_samples() {
        let at = |busy, total| Stats {
            cpu_busy_ticks: busy,
            cpu_total_ticks: total,
            ..Stats::default()
        };
        assert_eq!(at(150, 1400).cpu_percent_since(&at(100, 1000)), Some(12.5));
        assert_eq!(
            at(100, 1000).cpu_percent_since(&at(100, 1000)),
            None,
            "no time passed"
        );
        assert_eq!(
            at(10, 50).cpu_percent_since(&at(100, 1000)),
            None,
            "guest rebooted"
        );
        assert_eq!(at(0, 0).cpu_percent_since(&at(0, 0)), None, "older guest");
        assert_eq!(
            at(50, 400).cpu_percent_since(&at(0, 0)),
            None,
            "first sample"
        );
    }

    #[test]
    fn stats_from_an_older_guest_still_decode() {
        let old = r#"{"mem_total_kib":4,"mem_available_kib":1,"swap_total_kib":0,"swap_free_kib":0,"load1":0.5,"data_disk_total_bytes":0,"data_disk_used_bytes":0,"uptime_ms":1,"running_containers":0}"#;
        let s: Stats = serde_json::from_str(old).unwrap();
        assert_eq!(
            (s.cpu_total_ticks, s.cpu_percent, s.mem_used_kib()),
            (0, None, 3)
        );
    }
}

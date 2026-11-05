//! Boot the guest image and wait for the agent's `ready` event.
//!
//!   cargo run -p sparrowed-vm --example boot -- <guest dir> <data.img> [console.log]
//!
//! The binary must be signed with the virtualization entitlement first
//! (`make boot-example` does that).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sparrowed_proto::control::{self, Call, Event, GuestMessage, Request};
use sparrowed_vm::{Vm, VmSpec};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = PathBuf::from(&args[1]);
    let data = PathBuf::from(&args[2]);
    let console = args
        .get(3)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("console.log"));
    if !data.exists() {
        let f = std::fs::File::create(&data).unwrap();
        f.set_len(64 << 30).unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let t0 = Instant::now();
    let vm = Vm::start(
        VmSpec {
            kernel: dir.join("Image"),
            initramfs: dir.join("initramfs"),
            cmdline: "console=hvc0 quiet".into(),
            cpus: 4,
            memory_bytes: 3 << 30,
            root_disk: dir.join("root.erofs"),
            data_disk: Some(data),
            console_log: console,
            network: None,
            shares: vec![],
            rosetta: false,
        },
        tx,
    )
    .expect("start");
    println!(
        "[{:>6} ms] VM started (state {:?})",
        t0.elapsed().as_millis(),
        vm.state()
    );

    let fd = loop {
        match vm.connect(sparrowed_proto::CONTROL_PORT, Duration::from_secs(2)) {
            Ok(fd) => break fd,
            Err(_) => {
                if let Ok(ev) = rx.try_recv() {
                    panic!("VM stopped: {ev:?} fatal={:?}", vm.fatal_message());
                }
                if t0.elapsed() > Duration::from_secs(60) {
                    panic!("agent never came up; fatal={:?}", vm.fatal_message());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    println!(
        "[{:>6} ms] vsock control connected",
        t0.elapsed().as_millis()
    );
    let mut s = UnixStream::from(fd);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64;
    let hello = Request {
        id: 1,
        call: Call::Hello {
            host_version: "example".into(),
            protocol: 1,
            unix_nanos: now,
        },
    };
    s.write_all(&control::encode(&hello).unwrap()).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).unwrap() == 0 {
            panic!("control closed");
        }
        let msg: GuestMessage = control::decode(line.as_bytes()).unwrap();
        println!("[{:>6} ms] {}", t0.elapsed().as_millis(), line.trim());
        if let GuestMessage::Event(e) = msg {
            if let Event::Ready { .. } = e.event {
                println!("[{:>6} ms] READY", t0.elapsed().as_millis());
                break;
            }
        }
    }
    let req = Request {
        id: 2,
        call: Call::Stats,
    };
    s.write_all(&control::encode(&req).unwrap()).unwrap();
    line.clear();
    r.read_line(&mut line).unwrap();
    println!("stats: {}", line.trim());
    let req = Request {
        id: 3,
        call: Call::Shutdown,
    };
    s.write_all(&control::encode(&req).unwrap()).unwrap();
    let t1 = Instant::now();
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(ev) => println!(
            "[{:>6} ms] {ev:?} after shutdown request ({} ms)",
            t0.elapsed().as_millis(),
            t1.elapsed().as_millis()
        ),
        Err(_) => {
            println!("guest did not stop; forcing");
            vm.force_stop(Duration::from_secs(10)).unwrap();
        }
    }
}

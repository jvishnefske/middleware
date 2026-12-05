//! The operator's side of a node's telemetry: subscribe to one key space on
//! a Zenoh router and print the samples.
//!
//! ```text
//! cargo run --example mesh_sub --features zenoh -- [OPTIONS]
//!   --connect EP       router to connect to, e.g. tls/mesh.example:443
//!                      [tcp/127.0.0.1:7447]
//!   --tls-dir DIR      the operator's mutual-TLS files for a `tls/` router:
//!                      ca, cert and key, as the mesh CA writes them (the
//!                      same directory `mwctl --zenoh-tls-dir` takes)
//!   --key PREFIX       key space to receive, `PREFIX/**` [app]
//!   --exact KEY        one key instead of a prefix
//!   --count N          stop after N samples [1]
//!   --seconds N        stop after N seconds even with fewer [30]
//! ```
//!
//! One line per sample, `<key> <payload>` with the payload as text when it
//! is UTF-8 and hex otherwise. The exit status is 0 once `--count` samples
//! have arrived, 1 on a timeout, 2 on a usage or session error: enough for a
//! shell assertion (`scripts/e2e-remote.sh`, telemetry).
//!
//! `mwctl monitor` cannot do this: over Zenoh its link only answers
//! requests, so it receives no publications (`tools/mwctl/src/zlink.rs`).
use std::time::{Duration, Instant};

use middleware::zenoh::{ClientTls, SessionConfig, ZenohTransport};
use middleware::{Key, KeyFilter, Subscribe, Subscriber};

/// The largest sample received, as a payload publishes them.
const BUF: usize = 64 * 1024;

struct Args {
    connect: String,
    tls_dir: Option<std::path::PathBuf>,
    filter: String,
    exact: bool,
    count: usize,
    seconds: u64,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        connect: "tcp/127.0.0.1:7447".into(),
        tls_dir: None,
        filter: "app".into(),
        exact: false,
        count: 1,
        seconds: 30,
    };
    let mut it = std::env::args().skip(1);
    let need = |v: Option<String>, what: &str| v.ok_or(format!("{what} needs a value"));
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--connect" => a.connect = need(it.next(), "--connect")?,
            "--tls-dir" => a.tls_dir = Some(need(it.next(), "--tls-dir")?.into()),
            "--key" => {
                a.filter = need(it.next(), "--key")?;
                a.exact = false;
            }
            "--exact" => {
                a.filter = need(it.next(), "--exact")?;
                a.exact = true;
            }
            "--count" => {
                a.count = need(it.next(), "--count")?
                    .parse()
                    .map_err(|_| "--count takes a number".to_owned())?;
            }
            "--seconds" => {
                a.seconds = need(it.next(), "--seconds")?
                    .parse()
                    .map_err(|_| "--seconds takes a number".to_owned())?;
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.count == 0 {
        return Err("--count must be positive".into());
    }
    Ok(a)
}

/// The mutual-TLS files in `dir`, named as the mesh CA writes them.
fn tls(dir: &std::path::Path) -> Result<ClientTls, String> {
    let file = |name: &str| {
        let p = dir.join(name);
        if p.is_file() {
            Ok(p)
        } else {
            Err(format!(
                "{}: no {name} file (ca, cert and key are needed)",
                dir.display()
            ))
        }
    };
    Ok(ClientTls {
        ca: file("ca")?,
        cert: file("cert")?,
        key: file("key")?,
    })
}

/// A payload as text when it is UTF-8 without control characters, else hex.
fn describe(payload: &[u8]) -> String {
    match std::str::from_utf8(payload) {
        Ok(s) if !s.chars().any(char::is_control) => s.to_owned(),
        _ => payload.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> std::process::ExitCode {
    let a = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("mesh_sub: {e}");
            return std::process::ExitCode::from(2);
        }
    };
    let key = match Key::new(&a.filter) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("mesh_sub: key {:?}: {e:?}", a.filter);
            return std::process::ExitCode::from(2);
        }
    };
    let mut config = SessionConfig::new().client().connect(a.connect.clone());
    if let Some(dir) = &a.tls_dir {
        match tls(dir) {
            Ok(t) => config = config.client_tls(t),
            Err(e) => {
                eprintln!("mesh_sub: {e}");
                return std::process::ExitCode::from(2);
            }
        }
    }
    let config = match config.build() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mesh_sub: zenoh config: {e:?}");
            return std::process::ExitCode::from(2);
        }
    };
    let mut z = match ZenohTransport::open(config).await {
        Ok(z) => z,
        Err(e) => {
            eprintln!("mesh_sub: {}: {e:?}", a.connect);
            return std::process::ExitCode::from(2);
        }
    };
    let filter = if a.exact {
        KeyFilter::Exact(key)
    } else {
        KeyFilter::Prefix(key)
    };
    let mut sub = match z.subscribe(filter).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("mesh_sub: subscribe {:?}: {e:?}", a.filter);
            return std::process::ExitCode::from(2);
        }
    };
    let expr = if a.exact {
        a.filter.clone()
    } else {
        format!("{}/**", a.filter)
    };
    eprintln!(
        "mesh_sub: {} on {}, {} sample(s) or {} s",
        expr, a.connect, a.count, a.seconds
    );
    let end = Instant::now() + Duration::from_secs(a.seconds);
    let mut buf = vec![0u8; BUF];
    let mut seen = 0;
    while seen < a.count {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, sub.recv(&mut buf)).await {
            Ok(Ok(s)) => {
                println!("{} {}", s.key.as_str(), describe(s.payload));
                seen += 1;
            }
            Ok(Err(e)) => {
                eprintln!("mesh_sub: recv: {e:?}");
                return std::process::ExitCode::from(2);
            }
            Err(_) => break,
        }
    }
    if seen < a.count {
        eprintln!("mesh_sub: {seen}/{} sample(s) in {} s", a.count, a.seconds);
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

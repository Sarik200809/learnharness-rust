//! `learnharness-server` — the headless HTTP server (parity surface).
//!
//! Binds `--host`/`--port` (or `LH_HTTP_HOST`/`LH_HTTP_PORT`, or
//! `PORT`), default `127.0.0.1:0` ephemeral, prints the bound
//! `http://<addr>` as its first line, then serves until ctrl-c.
//! parity: PORT-PLAN lh-http design (09 Dec 2026).

use std::io::Write;
use std::net::{IpAddr, SocketAddr};

use anyhow::{bail, Context};
use lh_http::GuardConfig;
use lh_server::{App, AppConfig};

fn flag_value(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix(&prefix) {
            return Some(value.to_string());
        }
        if arg == name {
            return iter.next().cloned();
        }
    }
    None
}

fn env_or(args: &[String], flag: &str, envs: &[&str]) -> Option<String> {
    if let Some(value) = flag_value(args, flag) {
        return Some(value);
    }
    for name in envs {
        if let Ok(value) = std::env::var(name) {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

async fn resolve_addr(host: &str, port: u16) -> anyhow::Result<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    let mut addrs = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("could not resolve host {host}"))?;
    match addrs.next() {
        Some(addr) => Ok(addr),
        None => bail!("could not resolve host {host}"),
    }
}

/// Refuse a non-loopback bind when no desktop secret protects the
/// API: in browser-only guard mode (no `LH_DESKTOP_API_SECRET`) the
/// guard authorizes by host/origin alone, so binding e.g. `0.0.0.0`
/// would expose an unauthenticated LAN-wide API. The operator can
/// opt in explicitly with `LH_ALLOW_INSECURE_REMOTE=1`
/// (`allow_insecure_remote`).
fn validate_bind_security(
    addr: SocketAddr,
    guard: &GuardConfig,
    allow_insecure_remote: bool,
) -> Result<(), String> {
    if addr.ip().is_loopback() || guard.has_secret() || allow_insecure_remote {
        return Ok(());
    }
    Err(format!(
        "refusing to bind non-loopback {} without a desktop secret: \
         set LH_DESKTOP_API_SECRET, bind a loopback address, \
         or set LH_ALLOW_INSECURE_REMOTE=1 to accept the risk",
        addr.ip()
    ))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    {
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if arg == "--host" || arg == "--port" {
                if iter.next().is_none() {
                    bail!("usage: learnharness-server [--host <host>] [--port <port>]");
                }
            } else if arg.starts_with("--host=") || arg.starts_with("--port=") {
                continue;
            } else {
                bail!("usage: learnharness-server [--host <host>] [--port <port>]");
            }
        }
    }
    let host =
        env_or(&args, "--host", &["LH_HTTP_HOST"]).unwrap_or_else(|| "127.0.0.1".to_string());
    let port_text =
        env_or(&args, "--port", &["LH_HTTP_PORT", "PORT"]).unwrap_or_else(|| "0".to_string());
    let port: u16 = port_text
        .parse()
        .with_context(|| format!("invalid port: {port_text}"))?;
    let addr = resolve_addr(&host, port).await?;
    let guard = GuardConfig::from_env();
    let allow_insecure_remote =
        std::env::var("LH_ALLOW_INSECURE_REMOTE").ok().as_deref() == Some("1");
    if let Err(message) = validate_bind_security(addr, &guard, allow_insecure_remote) {
        bail!("{message}");
    }
    if !addr.ip().is_loopback() {
        eprintln!(
            "warning: binding non-loopback {} — the desktop guard still applies",
            addr.ip()
        );
    }
    let app = App::start(AppConfig::from_env()).await?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    println!("http://{bound}");
    std::io::stdout().flush()?;
    // Serve on the pre-bound listener so the printed address is the
    // real one (guarded router + graceful ctrl-c inside `serve_*`).
    lh_http::serve_with_listener(app, listener).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(ip: &str) -> SocketAddr {
        let text = if ip.contains(':') {
            format!("[{ip}]:8080")
        } else {
            format!("{ip}:8080")
        };
        text.parse().unwrap()
    }

    #[test]
    fn loopback_without_secret_is_allowed() {
        let guard = GuardConfig::browser();
        assert!(validate_bind_security(addr("127.0.0.1"), &guard, false).is_ok());
        assert!(validate_bind_security(addr("::1"), &guard, false).is_ok());
    }

    #[test]
    fn non_loopback_without_secret_is_refused() {
        let guard = GuardConfig::browser();
        let error = validate_bind_security(addr("0.0.0.0"), &guard, false).unwrap_err();
        assert!(error.contains("0.0.0.0"), "{error}");
        assert!(error.contains("LH_DESKTOP_API_SECRET"), "{error}");
        assert!(error.contains("LH_ALLOW_INSECURE_REMOTE=1"), "{error}");
        assert!(validate_bind_security(addr("192.168.1.10"), &guard, false).is_err());
    }

    #[test]
    fn non_loopback_with_secret_is_allowed() {
        let guard = GuardConfig::desktop("s".repeat(64));
        assert!(guard.has_secret());
        assert!(validate_bind_security(addr("0.0.0.0"), &guard, false).is_ok());
    }

    #[test]
    fn non_loopback_with_allow_insecure_remote_is_allowed() {
        let guard = GuardConfig::browser();
        assert!(validate_bind_security(addr("0.0.0.0"), &guard, true).is_ok());
    }
}

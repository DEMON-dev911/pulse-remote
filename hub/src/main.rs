mod db;
mod relay;
mod web;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::net::{IpAddr, SocketAddr};

#[derive(Parser)]
#[command(name = "pulse-hub", version, about = "Pulse Remote central hub")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start the hub and print the dashboard URL
    Start {
        /// Address to listen on: loopback, LAN or Tailscale IP
        #[arg(long, default_value = "127.0.0.1")]
        bind: IpAddr,
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Permit binding to a public or wildcard address
        #[arg(long)]
        allow_public: bool,
    },
    /// Manage pairing tokens
    Token {
        #[command(subcommand)]
        cmd: TokenCmd,
    },
    /// Generate a new dashboard password (restart the hub to drop existing logins)
    Password,
}

#[derive(Subcommand)]
enum TokenCmd {
    /// One-time pairing code, valid for 10 minutes
    New,
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            // 100.64.0.0/10 is the range Tailscale assigns from.
            v.is_loopback() || v.is_private() || v.is_link_local() || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn tailscale_ip() -> Option<IpAddr> {
    let out = std::process::Command::new("tailscale").args(["ip", "-4"]).output().ok()?;
    String::from_utf8(out.stdout).ok()?.lines().next()?.trim().parse().ok()
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Token { cmd: TokenCmd::New } => {
            let token = db::Db::open_default()?.new_pair_token()?;
            println!("Pairing token (one use, expires in 10 minutes):\n\n  {token}\n");
            println!("On the laptop to add:\n  pulse-agent pair --hub ws://<HOST_IP>:8080 --token {token}");
        }
        Cmd::Password => {
            let pw = db::Db::open_default()?.reset_password()?;
            println!("New dashboard password: {pw}");
        }
        Cmd::Start { bind, port, allow_public } => {
            if !is_private(bind) && !allow_public {
                bail!("{bind} is not a loopback, LAN or Tailscale address. Pass --allow-public if you really mean to expose the hub.");
            }
            let db = db::Db::open_default()?;
            let listener = tokio::net::TcpListener::bind(SocketAddr::new(bind, port)).await?;
            let addr = listener.local_addr()?;
            println!("Pulse Remote hub running\n  Dashboard: http://{addr}\n  Agents:    ws://{addr}");
            if db.has_password()? {
                println!("  Password:  set earlier; `pulse-hub password` makes a new one");
            } else {
                println!("  Password:  {}   (shown once; `pulse-hub password` makes a new one)", db.reset_password()?);
            }
            println!("\nPair a laptop (one use, expires in 10 minutes; `pulse-hub token new` for more):");
            println!("  pulse-agent pair --hub ws://{addr} --token {}", db.new_pair_token()?);
            if !bind.is_loopback() {
                println!("\nNote: traffic is unencrypted HTTP/WS. Use Tailscale, or only a network you trust.");
            } else if let Some(ip) = tailscale_ip() {
                println!("\nOnly this machine can connect. For your other laptops: pulse-hub start --bind {ip}");
            } else {
                println!("\nOnly this machine can connect. For your other laptops: pulse-hub start --bind <LAN_OR_TAILSCALE_IP>");
            }
            axum::serve(listener, web::router(web::App::new(db)))
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                    // Open WebSockets would otherwise hold shutdown forever.
                    std::process::exit(0);
                })
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_addresses_bind_by_default() {
        for ok in ["127.0.0.1", "::1", "192.168.1.5", "10.0.0.2", "100.64.0.1", "100.127.255.254", "fd7a:115c::1"] {
            assert!(is_private(ok.parse().unwrap()), "{ok}");
        }
        for no in ["0.0.0.0", "::", "8.8.8.8", "100.128.0.1", "172.32.0.1", "2001:4860::1"] {
            assert!(!is_private(no.parse().unwrap()), "{no}");
        }
    }
}

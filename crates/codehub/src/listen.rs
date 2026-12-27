//! Where a serving role listens.

use std::net::SocketAddr;

use clap::Args;

/// Where a serving role listens.
#[derive(Args, Debug)]
pub struct ListenOptions {
    /// The address to listen on; port 0 takes any free port.
    #[arg(long, env = "CODEHUB_LISTEN", default_value = "127.0.0.1:8080")]
    pub listen: SocketAddr,
    /// The address `/metrics` is served on, alone; the listening address then answers it 404.
    /// Where absent, the listening address serves it.
    #[arg(long, env = "CODEHUB_METRICS_LISTEN")]
    pub metrics_listen: Option<SocketAddr>,
}

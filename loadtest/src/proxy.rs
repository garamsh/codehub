//! Two pass-through proxies: an HTTP one that forwards every request to one upstream origin
//! unchanged and counts it, and a TCP one in front of the database that delays what the client
//! sends and counts the round trips.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::Failure;

/// The largest body the proxy forwards in either direction.
const BODY_LIMIT: usize = 1 << 20;

/// Headers that describe one connection and are not forwarded.
const CONNECTION_HEADERS: [&str; 7] = [
    "host",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-length",
    "te",
    "upgrade",
];

struct Shared {
    http: reqwest::Client,
    upstream: String,
    count: AtomicU64,
}

/// A proxy to one upstream origin, listening on a port of its own until dropped.
pub struct Proxy {
    shared: Arc<Shared>,
    /// The origin to point a client at.
    pub origin: String,
    task: JoinHandle<()>,
}

impl Proxy {
    /// Starts a proxy to `upstream`, an origin such as `http://127.0.0.1:18082`, on a free port.
    ///
    /// # Errors
    ///
    /// Fails where no port can be bound.
    pub async fn start(upstream: &str) -> Result<Self, Failure> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let shared = Arc::new(Shared {
            http: crate::api::client(),
            upstream: upstream.trim_end_matches('/').to_owned(),
            count: AtomicU64::new(0),
        });
        let app = Router::new().fallback(forward).with_state(shared.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            shared,
            origin,
            task,
        })
    }

    /// How many requests have arrived.
    pub fn count(&self) -> u64 {
        self.shared.count.load(Ordering::Relaxed)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn copy_headers(from: &HeaderMap) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in from {
        if !CONNECTION_HEADERS.contains(&name.as_str()) {
            headers.append(name.clone(), value.clone());
        }
    }
    headers
}

fn bad_gateway() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    response
}

async fn forward(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    shared.count.fetch_add(1, Ordering::Relaxed);
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return bad_gateway();
    };
    let target = match parts.uri.path_and_query() {
        Some(path) => format!("{}{path}", shared.upstream),
        None => shared.upstream.clone(),
    };
    let sent = shared
        .http
        .request(parts.method, target)
        .headers(copy_headers(&parts.headers))
        .body(body)
        .send()
        .await;
    let Ok(answer) = sent else {
        return bad_gateway();
    };
    let status = answer.status();
    let headers = copy_headers(answer.headers());
    let Ok(bytes) = answer.bytes().await else {
        return bad_gateway();
    };
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// A TCP proxy to one upstream address, listening on a port of its own until dropped. What a client
/// sends reaches the upstream a delay later, and each client write that follows an answer counts as
/// one round trip; the answers pass back undelayed.
pub struct Relay {
    round_trips: Arc<AtomicU64>,
    /// The delay in nanoseconds, read for each piece a client sends.
    delay: Arc<AtomicU64>,
    /// The `host:port` to point a client at.
    pub address: String,
    task: JoinHandle<()>,
}

impl Relay {
    /// Starts a relay to `upstream`, a `host:port`, on a free port, delaying by `delay`.
    ///
    /// # Errors
    ///
    /// Fails where no port can be bound.
    pub async fn start(upstream: &str, delay: Duration) -> Result<Self, Failure> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.to_string();
        let round_trips = Arc::new(AtomicU64::new(0));
        let delay = Arc::new(AtomicU64::new(nanos(delay)));
        let upstream = upstream.to_owned();
        let (counter, held) = (round_trips.clone(), delay.clone());
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let upstream = upstream.clone();
                let (counter, held) = (counter.clone(), held.clone());
                tokio::spawn(async move {
                    if let Ok(server) = TcpStream::connect(&upstream).await {
                        connect(client, server, held, counter).await;
                    }
                });
            }
        });
        Ok(Self {
            round_trips,
            delay,
            address,
            task,
        })
    }

    /// Delays what clients send from now on by `delay`, on the connections already open too.
    pub fn set_delay(&self, delay: Duration) {
        self.delay.store(nanos(delay), Ordering::Relaxed);
    }

    /// How many round trips have been made, over every connection.
    pub fn round_trips(&self) -> u64 {
        self.round_trips.load(Ordering::Relaxed)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `delay` in whole nanoseconds, at most `u64::MAX`.
fn nanos(delay: Duration) -> u64 {
    u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX)
}

/// The largest piece read from either side at once.
const CHUNK: usize = 64 * 1024;

/// Relays `client` to `server` until either side closes.
async fn connect(
    client: TcpStream,
    server: TcpStream,
    delay: Arc<AtomicU64>,
    round_trips: Arc<AtomicU64>,
) {
    let _ = client.set_nodelay(true);
    let _ = server.set_nodelay(true);
    let (client_read, client_write) = client.into_split();
    let (server_read, server_write) = server.into_split();
    // True where the server has answered since the client last wrote; the first write counts too.
    let answered = Arc::new(AtomicBool::new(true));
    let (sender, receiver) = mpsc::unbounded_channel();
    tokio::join!(
        requests(client_read, sender, delay, answered.clone(), round_trips),
        deliver(receiver, server_write),
        answers(server_read, client_write, answered),
    );
}

/// Reads what the client sends and queues it to reach the server at its time.
async fn requests(
    mut from: OwnedReadHalf,
    to: mpsc::UnboundedSender<(Instant, Vec<u8>)>,
    delay: Arc<AtomicU64>,
    answered: Arc<AtomicBool>,
    round_trips: Arc<AtomicU64>,
) {
    let mut buffer = vec![0; CHUNK];
    while let Ok(read) = from.read(&mut buffer).await {
        let Some(piece) = buffer.get(..read).filter(|piece| !piece.is_empty()) else {
            break;
        };
        if answered.swap(false, Ordering::Relaxed) {
            round_trips.fetch_add(1, Ordering::Relaxed);
        }
        let due = Instant::now() + Duration::from_nanos(delay.load(Ordering::Relaxed));
        if to.send((due, piece.to_vec())).is_err() {
            break;
        }
    }
}

/// Writes each queued piece to the server once its time has come, in order.
async fn deliver(mut from: mpsc::UnboundedReceiver<(Instant, Vec<u8>)>, mut to: OwnedWriteHalf) {
    while let Some((due, piece)) = from.recv().await {
        tokio::time::sleep_until(due).await;
        if to.write_all(&piece).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
}

/// Passes the server's answers back to the client, marking each as an answer before it is written,
/// so the client's next write cannot be read before the mark.
async fn answers(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, answered: Arc<AtomicBool>) {
    let mut buffer = vec![0; CHUNK];
    while let Ok(read) = from.read(&mut buffer).await {
        let Some(piece) = buffer.get(..read).filter(|piece| !piece.is_empty()) else {
            break;
        };
        answered.store(true, Ordering::Relaxed);
        if to.write_all(piece).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
}

#[cfg(test)]
mod tests {
    use axum::routing::post;

    use super::*;

    async fn upstream() -> String {
        let app = Router::new().route(
            "/echo",
            post(|body: String| async move { format!("got {body}") }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        origin
    }

    #[tokio::test]
    async fn forwards_each_request_unchanged_and_counts_it() {
        let proxy = Proxy::start(&upstream().await).await.unwrap();
        let client = crate::api::client();

        for round in 1..=3 {
            let answer = client
                .post(format!("{}/echo", proxy.origin))
                .body("ping")
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status(), 200);
            assert_eq!(answer.text().await.unwrap(), "got ping");
            assert_eq!(proxy.count(), round);
        }

        // The control: a path the upstream does not serve is answered by the upstream with its 404
        // and counted, so the proxy passes statuses through and is not what answered.
        let missing = client
            .post(format!("{}/other", proxy.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);
        assert_eq!(proxy.count(), 4);
    }

    /// A server that answers each piece it reads with the same bytes.
    async fn echo() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buffer = [0; 64];
                    while let Ok(read) = stream.read(&mut buffer).await {
                        if read == 0 || stream.write_all(&buffer[..read]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        address
    }

    /// Writes `text` and reads back as many bytes.
    async fn exchange(stream: &mut TcpStream, text: &[u8]) -> Vec<u8> {
        stream.write_all(text).await.unwrap();
        let mut answer = vec![0; text.len()];
        stream.read_exact(&mut answer).await.unwrap();
        answer
    }

    #[tokio::test]
    async fn counts_one_round_trip_for_each_write_that_follows_an_answer() {
        let upstream = echo().await;
        let relay = Relay::start(&upstream, Duration::ZERO).await.unwrap();
        let mut stream = TcpStream::connect(&relay.address).await.unwrap();
        for round in 1..=3 {
            assert_eq!(exchange(&mut stream, b"ping").await, b"ping");
            assert_eq!(relay.round_trips(), round);
        }

        // The control: a second write made before any answer could arrive is part of the first
        // round trip. The delay holds "x" back, so the upstream cannot have answered when "y" goes.
        let held = Relay::start(&upstream, Duration::from_millis(200))
            .await
            .unwrap();
        let mut pipelined = TcpStream::connect(&held.address).await.unwrap();
        pipelined.write_all(b"x").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        pipelined.write_all(b"y").await.unwrap();
        let mut both = [0; 2];
        pipelined.read_exact(&mut both).await.unwrap();
        assert_eq!(&both, b"xy");
        assert_eq!(held.round_trips(), 1);
        assert_eq!(exchange(&mut pipelined, b"z").await, b"z");
        assert_eq!(held.round_trips(), 2);
    }

    #[tokio::test]
    async fn delays_what_the_client_sends_by_the_delay_it_was_given() {
        let delay = Duration::from_millis(200);
        let upstream = echo().await;
        let delayed = Relay::start(&upstream, delay).await.unwrap();
        let mut stream = TcpStream::connect(&delayed.address).await.unwrap();
        for _ in 0..3 {
            let started = Instant::now();
            assert_eq!(exchange(&mut stream, b"ping").await, b"ping");
            assert!(started.elapsed() >= delay, "{:?}", started.elapsed());
        }

        // The control: a relay whose delay of an hour is set to none answers, so what is set is
        // what delays.
        let reset = Relay::start(&upstream, Duration::from_secs(3600))
            .await
            .unwrap();
        let mut stream = TcpStream::connect(&reset.address).await.unwrap();
        reset.set_delay(Duration::ZERO);
        let answered =
            tokio::time::timeout(Duration::from_secs(30), exchange(&mut stream, b"ping"));
        assert_eq!(answered.await.expect("still delayed"), b"ping");
    }
}

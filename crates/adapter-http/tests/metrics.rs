//! The scrape of `/metrics` (ADR 0056) as a deployment's scaler reads it: each runner pool's queued
//! and held jobs (ADR 0080), set by the backlog gauges and rendered by a Prometheus recorder.

use std::sync::Arc;

use app::observability::BacklogGauges;
use app::port::driven::checks::backlog::{Backlog, BacklogError, BacklogReading, PoolBacklog};
use axum::http::StatusCode;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};

/// A scrape that renders what the recorder of `handle` holds.
struct Recorded(PrometheusHandle);

impl adapter_http::Scrape for Recorded {
    fn render(&self) -> String {
        self.0.render()
    }
}

/// A backlog that reads `pools` and nothing queued by label set.
struct Pools(Vec<PoolBacklog>);

#[async_trait::async_trait]
impl Backlog for Pools {
    async fn read(&self) -> Result<BacklogReading, BacklogError> {
        Ok(BacklogReading {
            queues: Vec::new(),
            pools: self.0.clone(),
            outbox_pending: 0,
        })
    }
}

#[cfg(test)]
fn pool(organisation: &str, name: &str, queued: u64, held: u64) -> PoolBacklog {
    PoolBacklog {
        organisation: organisation.parse().unwrap(),
        pool: name.parse().unwrap(),
        queued,
        held,
    }
}

/// The status and text of a GET of `/metrics` from the scrape router over `handle`.
#[cfg(test)]
async fn scrape(handle: PrometheusHandle) -> (StatusCode, String) {
    use tower::ServiceExt;
    let router = adapter_http::metrics_router(Arc::new(Recorded(handle)));
    let request = axum::http::Request::builder()
        .uri("/metrics")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn the_scrape_shows_the_queued_and_held_jobs_of_each_of_two_pools() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _installed = metrics::set_default_local_recorder(&recorder);
    let backlog = Pools(vec![
        pool("acme", "builders", 3, 1),
        pool("acme", "vms", 0, 2),
    ]);
    BacklogGauges::new().update(&backlog).await.unwrap();

    let (status, text) = scrape(handle).await;

    assert_eq!(status, StatusCode::OK);
    let mut series: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("codehub_runner_pool_jobs_"))
        .collect();
    let mut expected = vec![
        "codehub_runner_pool_jobs_held{organisation=\"acme\",pool=\"builders\"} 1",
        "codehub_runner_pool_jobs_held{organisation=\"acme\",pool=\"vms\"} 2",
        "codehub_runner_pool_jobs_queued{organisation=\"acme\",pool=\"builders\"} 3",
        "codehub_runner_pool_jobs_queued{organisation=\"acme\",pool=\"vms\"} 0",
    ];
    series.sort_unstable();
    expected.sort_unstable();
    assert_eq!(series, expected, "{text}");
}

//! The span of a request a bot makes carries the bot (ADR 0101). The only test of its binary, so
//! that no other test reaches the span's callsite while no subscriber is set.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::domain::access::actor::{Act, ActEntry};
use axum::http::StatusCode;
use common::Api;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

/// A span and the fields it was given or recorded, by name.
#[cfg(test)]
type SpanFields = (Id, BTreeMap<String, String>);

/// Each `http.request` span, in the order the spans were opened.
#[cfg(test)]
#[derive(Clone, Default)]
struct RequestSpans(Arc<Mutex<Vec<SpanFields>>>);

#[cfg(test)]
impl RequestSpans {
    fn fields(&self) -> Vec<BTreeMap<String, String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, fields)| fields.clone())
            .collect()
    }
}

#[cfg(test)]
struct Fields<'a>(&'a mut BTreeMap<String, String>);

#[cfg(test)]
impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

#[cfg(test)]
impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for RequestSpans {
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        if attributes.metadata().name() == "http.request" {
            let mut fields = BTreeMap::new();
            attributes.record(&mut Fields(&mut fields));
            self.0.lock().unwrap().push((id.clone(), fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        let mut spans = self.0.lock().unwrap();
        if let Some((_, fields)) = spans.iter_mut().find(|(span, _)| span == id) {
            values.record(&mut Fields(fields));
        }
    }

    fn on_event(&self, _: &Event<'_>, _: Context<'_, S>) {}
}

/// The fields of the span that names a party acting for the caller, beside the request's own.
#[cfg(test)]
fn actor_fields(fields: &BTreeMap<String, String>) -> BTreeMap<&str, &str> {
    [
        "actor.issuer",
        "actor.subject",
        "actor.chain",
        "device",
        "bot_run",
    ]
    .into_iter()
    .filter_map(|name| fields.get(name).map(|value| (name, value.as_str())))
    .collect()
}

#[tokio::test]
async fn the_span_of_a_bots_request_carries_the_bot_its_chain_device_and_run() {
    let spans = RequestSpans::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(spans.clone()));
    let api = Api::new();
    let own = api.token("ada");
    let bot = "token-ada-bot-with-chain";
    let act = Act::from_entries(
        "https://id.test",
        [
            ActEntry {
                issuer: None,
                subject: "grn:root/iam/bot/b2",
            },
            ActEntry {
                issuer: Some("https://earlier.test"),
                subject: "grn:root/iam/bot/b1",
            },
        ],
        Some("grn:root/iam/device/d1".to_owned()),
        Some("run-7".to_owned()),
    )
    .unwrap()
    .unwrap();
    api.stores
        .identity
        .register_acting(&bot.parse().unwrap(), Api::identity("ada"), act);

    // The control: the owner's own request, whose span names no party acting for it.
    let mine = api.get("/v1/principal", &own).await;
    let theirs = api.get("/v1/principal", bot).await;

    assert_eq!(mine.status, StatusCode::OK);
    assert_eq!(theirs.status, StatusCode::OK);
    let recorded = spans.fields();
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!(actor_fields(&recorded[0]), BTreeMap::new());
    assert_eq!(
        actor_fields(&recorded[1]),
        BTreeMap::from([
            ("actor.issuer", "https://id.test"),
            ("actor.subject", "grn:root/iam/bot/b2"),
            ("actor.chain", "https://earlier.test grn:root/iam/bot/b1"),
            ("device", "grn:root/iam/device/d1"),
            ("bot_run", "run-7"),
        ])
    );
}

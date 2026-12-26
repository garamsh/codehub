//! The audit record of a call a bot makes (ADR 0101). The only test of its binary, so that no
//! other test reaches the audit line's callsite while no subscriber is set.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use adapter_memory::{MemoryIdentityVerification, MemoryPrincipalDirectory};
use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::credential::{Credential, Presentation};
use app::domain::organisation::principal::Identity;
use app::port::driving::organisation::authentication::Authentication;
use app::use_case::organisation::authentication::AuthenticationService;
use test_support::contract::actors;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// The fields of each event of the audit target, by name.
#[cfg(test)]
#[derive(Clone, Default)]
struct AuditRecords(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

#[cfg(test)]
#[derive(Default)]
struct Fields(BTreeMap<String, String>);

#[cfg(test)]
impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

#[cfg(test)]
impl<S: Subscriber> Layer<S> for AuditRecords {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "codehub::audit" {
            let mut fields = Fields::default();
            event.record(&mut fields);
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

#[tokio::test]
async fn a_bots_call_is_audited_with_its_actor_chain_device_and_run() {
    let records = AuditRecords::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(records.clone()));
    let identity = Arc::new(MemoryIdentityVerification::default());
    let authentication = AuthenticationService::new(
        Arc::clone(&identity) as Arc<_>,
        Arc::new(MemoryPrincipalDirectory::default()),
    );
    let ada = Identity::new("https://id.test", "ada").unwrap();
    let own: Credential = "token-ada".parse().unwrap();
    identity.register(&own, ada.clone());
    let bot: Credential = "token-ada-bot".parse().unwrap();
    let act = Act::from_entries(
        "https://id.test",
        [
            ActEntry {
                issuer: None,
                subject: actors::BOT,
            },
            ActEntry {
                issuer: Some("https://earlier.test"),
                subject: "grn:root/iam/bot/first",
            },
        ],
        Some("grn:root/iam/device/d1".to_owned()),
        Some("run-7".to_owned()),
    )
    .unwrap()
    .unwrap();
    identity.register_acting(&bot, ada, act);

    // The control: the owner's own call is recorded as before, with no audit line of a bot.
    let principal = authentication
        .authenticate(&Presentation::bearer(own))
        .await
        .unwrap()
        .principal()
        .id();
    assert!(records.0.lock().unwrap().is_empty());

    authentication
        .authenticate(&Presentation::bearer(bot))
        .await
        .unwrap();

    let audited = records.0.lock().unwrap().clone();
    let expected = BTreeMap::from(
        [
            ("principal", principal.to_string()),
            ("actor.issuer", "https://id.test".to_owned()),
            ("actor.subject", actors::BOT.to_owned()),
            (
                "actor.chain",
                "https://earlier.test grn:root/iam/bot/first".to_owned(),
            ),
            ("device", "grn:root/iam/device/d1".to_owned()),
            ("bot_run", "run-7".to_owned()),
            ("message", "a party acts for the principal".to_owned()),
        ]
        .map(|(name, value)| (name.to_owned(), value)),
    );
    assert_eq!(audited, [expected]);
}

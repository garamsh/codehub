//! What a bot's token delegates and the key it is bound to (ADR 0102): an action its scope does
//! not name is denied before the decision port is asked, and a token bound to a key is used only
//! with a fresh proof of that key, once.

#[cfg(test)]
pub mod common;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use adapter_memory::{MemoryIdentityVerification, MemoryPrincipalDirectory};
use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::credential::{Credential, KeyProof, Presentation};
use app::domain::organisation::delegation::{Binding, Delegation, Scope};
use app::domain::organisation::deletion::Retention;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::{Caller, Identity};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::identity_verification::{IdentityError, Verified};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::authentication::{Authentication, AuthenticationError};
use app::port::driving::organisation::repositories::{Repositories, RepositoriesError};
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::authentication::{AuthenticationService, PROOF_WINDOW};
use app::use_case::organisation::repositories::{RepositoriesAdapters, RepositoriesService};
use common::Harness;
use test_support::contract::{Deployment, someone};

const ISSUER: &str = "https://login.test";
const JKT: &str = "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I";

#[cfg(test)]
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[cfg(test)]
fn credential(text: &str) -> Credential {
    text.parse().unwrap()
}

/// The act of the bot `grn:acme/iam/bot/b`.
#[cfg(test)]
fn bot_act() -> Act {
    Act::from_entries(
        ISSUER,
        [ActEntry {
            issuer: None,
            subject: "grn:acme/iam/bot/b",
        }],
        None,
        None,
    )
    .unwrap()
    .unwrap()
}

/// Authentication over `identity` and a principal directory of its own.
#[cfg(test)]
fn authentication(identity: &Arc<MemoryIdentityVerification>) -> AuthenticationService {
    AuthenticationService::new(
        Arc::clone(identity) as Arc<_>,
        Arc::new(MemoryPrincipalDirectory::default()),
    )
}

/// A decision point that allows everything and keeps the actions it was asked about, so that a
/// denial can only come from before it.
#[cfg(test)]
#[derive(Default)]
struct AllowingAll {
    asked: Mutex<Vec<Action>>,
}

#[cfg(test)]
#[async_trait::async_trait]
impl AuthorisationDecision for AllowingAll {
    async fn decide(
        &self,
        _subject: &Caller,
        action: Action,
        _resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(action);
        Ok(Decision::Allow)
    }
}

#[tokio::test]
async fn an_action_the_bots_scope_does_not_name_is_denied_without_asking_and_one_it_names_is_asked()
{
    let harness = Harness::start().await;
    let acme: OrganisationName = "acme".parse().unwrap();
    let app: RepositoryName = "app".parse().unwrap();
    harness
        .directory
        .create_organisation(&acme, &someone())
        .await
        .unwrap();
    harness
        .directory
        .create_repository(&acme, &app)
        .await
        .unwrap();
    let identity = Arc::new(MemoryIdentityVerification::default());
    let owner = Identity::new(ISSUER, "ada").unwrap();
    identity.register(&credential("token-ada"), owner.clone());
    identity.register_acting(
        &credential("token-bot"),
        owner,
        bot_act().delegated(Delegation::new(Scope::parse("codehub:repo.read"), u64::MAX)),
    );
    let authentication = authentication(&identity);
    let ada = authentication
        .authenticate(&"token-ada".parse().unwrap())
        .await
        .unwrap();
    let bot = authentication
        .authenticate(&"token-bot".parse().unwrap())
        .await
        .unwrap();
    let decisions = Arc::new(AllowingAll::default());
    let repositories = RepositoriesService::new(
        RepositoriesAdapters {
            directory: harness.directory.clone(),
            authorisation: decisions.clone(),
            membership: harness.membership.clone(),
            changes: harness.changes.clone(),
            delivery: harness.delivery.clone(),
        },
        Administration::BuiltIn,
        Retention::default(),
    );
    let other: RepositoryName = "other".parse().unwrap();

    assert!(
        repositories
            .find_repository(&bot, &acme, &app)
            .await
            .is_ok()
    );
    assert!(matches!(
        repositories.create_repository(&bot, &acme, &other).await,
        Err(RepositoriesError::Access(AccessError::Denied(
            Action::CreateRepository
        )))
    ));
    assert_eq!(*decisions.asked.lock().unwrap(), [Action::Read]);
    // The control: the owner's own call, with no actor, is asked and allowed.
    assert!(
        repositories
            .create_repository(&ada, &acme, &other)
            .await
            .is_ok()
    );
    assert_eq!(
        *decisions.asked.lock().unwrap(),
        [Action::Read, Action::CreateRepository]
    );
}

#[tokio::test]
async fn a_bot_that_is_delegated_nothing_takes_no_action() {
    let identity = Arc::new(MemoryIdentityVerification::default());
    identity.register_verified(
        &credential("token-bot"),
        Verified {
            identity: Identity::new(ISSUER, "ada").unwrap(),
            act: Some(bot_act().delegated(Delegation::new(Scope::default(), u64::MAX))),
            binding: None,
        },
    );
    let bot = authentication(&identity)
        .authenticate(&"token-bot".parse().unwrap())
        .await
        .unwrap();
    let harness = Harness::start().await;
    let acme: OrganisationName = "acme".parse().unwrap();
    harness
        .directory
        .create_organisation(&acme, &someone())
        .await
        .unwrap();
    let decisions = Arc::new(AllowingAll::default());
    let repositories = RepositoriesService::new(
        RepositoriesAdapters {
            directory: harness.directory.clone(),
            authorisation: decisions.clone(),
            membership: harness.membership.clone(),
            changes: harness.changes.clone(),
            delivery: harness.delivery.clone(),
        },
        Administration::BuiltIn,
        Retention::default(),
    );

    assert!(matches!(
        repositories
            .create_repository(&bot, &acme, &"app".parse().unwrap())
            .await,
        Err(RepositoriesError::Access(AccessError::Denied(
            Action::CreateRepository
        )))
    ));
    assert!(decisions.asked.lock().unwrap().is_empty());
}

/// Authentication over one credential, `token`, verified as bound by `binding`.
#[cfg(test)]
fn bound(binding: Option<Binding>) -> AuthenticationService {
    let identity = Arc::new(MemoryIdentityVerification::default());
    identity.register_verified(
        &credential("token"),
        Verified {
            identity: Identity::new(ISSUER, "ada").unwrap(),
            act: None,
            binding,
        },
    );
    authentication(&identity)
}

/// `token` sent under DPoP with a proof by the key `thumbprint`, its `jti` `id`, issued at
/// `issued_at`.
#[cfg(test)]
fn proved(thumbprint: &str, id: &str, issued_at: u64) -> Presentation {
    Presentation::dpop(
        credential("token"),
        KeyProof::new(thumbprint.to_owned(), id.to_owned(), issued_at),
    )
}

#[cfg(test)]
fn rejected() -> Result<(), AuthenticationError> {
    Err(AuthenticationError::Identity(IdentityError::Rejected))
}

#[cfg(test)]
async fn outcome(
    authentication: &AuthenticationService,
    presented: &Presentation,
) -> Result<(), AuthenticationError> {
    authentication.authenticate(presented).await.map(|_| ())
}

#[tokio::test]
async fn a_key_bound_token_is_used_with_a_proof_of_its_key_and_refused_without_one() {
    let authentication = bound(Some(Binding::Key(JKT.to_owned())));
    let bearer = Presentation::bearer(credential("token"));

    assert_eq!(outcome(&authentication, &bearer).await, rejected());
    assert_eq!(
        outcome(&authentication, &proved("another-key", "p1", now())).await,
        rejected()
    );
    assert_eq!(
        outcome(&authentication, &proved(JKT, "p2", now())).await,
        Ok(())
    );
}

#[tokio::test]
async fn a_proof_is_accepted_once_and_its_replay_refused() {
    let authentication = bound(Some(Binding::Key(JKT.to_owned())));
    let proof = proved(JKT, "p1", now());

    assert_eq!(outcome(&authentication, &proof).await, Ok(()));
    assert_eq!(outcome(&authentication, &proof).await, rejected());
    // The control: a new proof by the same key is accepted.
    assert_eq!(
        outcome(&authentication, &proved(JKT, "p2", now())).await,
        Ok(())
    );
}

#[tokio::test]
async fn a_proof_issued_further_from_now_than_the_window_is_refused() {
    let authentication = bound(Some(Binding::Key(JKT.to_owned())));
    let far = PROOF_WINDOW + 30;

    assert_eq!(
        outcome(&authentication, &proved(JKT, "old", now() - far)).await,
        rejected()
    );
    assert_eq!(
        outcome(&authentication, &proved(JKT, "ahead", now() + far)).await,
        rejected()
    );
    assert_eq!(
        outcome(
            &authentication,
            &proved(JKT, "recent", now() - PROOF_WINDOW / 2)
        )
        .await,
        Ok(())
    );
}

#[tokio::test]
async fn a_bearer_token_goes_with_no_proof_and_a_certificate_binding_is_never_proved() {
    let unbound = bound(None);
    let certificate = bound(Some(Binding::Certificate("certificate".to_owned())));

    assert_eq!(
        outcome(&unbound, &Presentation::bearer(credential("token"))).await,
        Ok(())
    );
    assert_eq!(
        outcome(&unbound, &proved(JKT, "p1", now())).await,
        rejected()
    );
    assert_eq!(
        outcome(&certificate, &Presentation::bearer(credential("token"))).await,
        rejected()
    );
    assert_eq!(
        outcome(&certificate, &proved("certificate", "p2", now())).await,
        rejected()
    );
}

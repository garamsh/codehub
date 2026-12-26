//! The AuthZEN adapter against the test decision point (Cerbos, with a token endpoint inside the
//! test issuing its bearer token by `private_key_jwt`), and against a stub server for the requests
//! it sends and the answers the decision point cannot be made to give.

use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapter_authzen::AuthzenAuthorisationDecision;
use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::{Caller, Identity, Principal, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::path::{Component, Path};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use jwt_signer::Signer;
use oauth_client::{Authentication, PinnedCa, TokenClient};
use serde_json::{Value, json};
use test_support::TokenEndpoint;
use test_support::tls::{Authority, TlsServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[cfg(test)]
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run through `make test`"))
}

#[cfg(test)]
fn organisation(name: &str) -> OrganisationName {
    OrganisationName::from_str(name).unwrap()
}

#[cfg(test)]
fn org(name: &str) -> Resource {
    Resource::Organisation(organisation(name))
}

#[cfg(test)]
fn repository(organisation_name: &str, name: &str) -> Resource {
    Resource::Repository {
        organisation: organisation(organisation_name),
        name: RepositoryName::from_str(name).unwrap(),
        repository: RepositoryId::new(7),
    }
}

#[cfg(test)]
fn path(organisation_name: &str, name: &str, path: &str) -> Resource {
    Resource::Path {
        organisation: organisation(organisation_name),
        name: RepositoryName::from_str(name).unwrap(),
        repository: RepositoryId::new(7),
        path: Path::from_str(path).unwrap(),
    }
}

/// A principal known by the identity `subject` of `issuer`. Its id is fixed: the adapter sends the
/// identity and never the id.
#[cfg(test)]
fn principal_of(issuer: &str, subject: &str) -> Caller {
    Caller::from(Principal::new(
        PrincipalId::new_v7(1, [0; 10]),
        Identity::new(issuer, subject).unwrap(),
    ))
}

/// The principal `subject` of the test identity provider.
#[cfg(test)]
fn principal(subject: &str) -> Caller {
    principal_of(&env("CODEHUB_TEST_KEYCLOAK_ISSUER"), subject)
}

#[cfg(test)]
fn alice() -> Caller {
    principal(&env("CODEHUB_TEST_KEYCLOAK_SUBJECT_ALICE"))
}

#[cfg(test)]
fn bob() -> Caller {
    principal(&env("CODEHUB_TEST_KEYCLOAK_SUBJECT_BOB"))
}

/// The client id template of the clients the adapter authenticates as, one per organisation.
#[cfg(test)]
const TEMPLATE: &str = "codehub-{organisation}";

/// A token client for `token_endpoint` of the server `issuer` that authenticates by assertions
/// `signer` signs.
#[cfg(test)]
fn assertion_tokens(
    token_endpoint: &str,
    issuer: &str,
    signer: Arc<dyn Signer>,
) -> Arc<TokenClient> {
    Arc::new(
        TokenClient::new(
            token_endpoint,
            None,
            Authentication::PrivateKeyJwt {
                client_id_template: TEMPLATE.to_owned(),
                signer,
                issuer: issuer.to_owned(),
            },
            None,
            Duration::from_secs(10),
        )
        .unwrap(),
    )
}

/// An adapter for the decision point at `url`, with tokens from `endpoint` by assertions `signer`
/// signs.
#[cfg(test)]
fn adapter_of(
    url: &str,
    endpoint: &TokenEndpoint,
    signer: Arc<dyn Signer>,
) -> AuthzenAuthorisationDecision {
    AuthzenAuthorisationDecision::new(
        url,
        assertion_tokens(endpoint.url(), endpoint.issuer(), signer),
        None,
        Duration::from_secs(10),
    )
    .unwrap()
}

/// An adapter for the test decision point, with tokens from a token endpoint of its own that holds
/// the adapter's key; the endpoint is returned to be kept for as long as the adapter is used.
#[cfg(test)]
async fn real_adapter() -> (TokenEndpoint, AuthzenAuthorisationDecision) {
    let endpoint = TokenEndpoint::start(TEMPLATE).await;
    let adapter = adapter_of(
        &env("CODEHUB_TEST_AUTHZEN_URL"),
        &endpoint,
        endpoint.signer(),
    );
    (endpoint, adapter)
}

#[cfg(test)]
async fn decide(
    adapter: &AuthzenAuthorisationDecision,
    subject: &Caller,
    action: Action,
    resource: &Resource,
) -> Decision {
    adapter.decide(subject, action, resource).await.unwrap()
}

#[tokio::test]
async fn decides_actions_on_organisations() {
    let (_tokens, adapter) = real_adapter().await;

    assert_eq!(
        decide(&adapter, &alice(), Action::CreateOrganisation, &org("acme")).await,
        Decision::Allow
    );
    assert_eq!(
        decide(&adapter, &alice(), Action::AdministerMembers, &org("acme")).await,
        Decision::Allow
    );
    assert_eq!(
        decide(&adapter, &alice(), Action::CreateRepository, &org("beta")).await,
        Decision::Allow
    );
    // The control for the denials: the same principal and organisation, a granted action.
    assert_eq!(
        decide(&adapter, &alice(), Action::CreateOrganisation, &org("beta")).await,
        Decision::Deny
    );
    assert_eq!(
        decide(
            &adapter,
            &alice(),
            Action::CreateOrganisation,
            &org("gamma")
        )
        .await,
        Decision::Deny
    );
    assert_eq!(
        decide(&adapter, &bob(), Action::CreateOrganisation, &org("acme")).await,
        Decision::Deny
    );
}

#[tokio::test]
async fn decides_actions_on_repositories() {
    let (_tokens, adapter) = real_adapter().await;
    let app = repository("acme", "app");

    assert_eq!(
        decide(&adapter, &bob(), Action::Read, &app).await,
        Decision::Allow
    );
    assert_eq!(
        decide(&adapter, &alice(), Action::Write, &app).await,
        Decision::Allow
    );
    // A repository asked without a path means "write somewhere in it", the question before an
    // upload, as the built-in adapter reads it: bob, who may write under docs/, is allowed it.
    assert_eq!(
        decide(&adapter, &bob(), Action::Write, &app).await,
        Decision::Allow
    );
    // Controls: bob may not read another repository, nor alice one outside acme.
    assert_eq!(
        decide(&adapter, &bob(), Action::Read, &repository("acme", "lib")).await,
        Decision::Deny
    );
    assert_eq!(
        decide(&adapter, &alice(), Action::Read, &repository("beta", "app")).await,
        Decision::Deny
    );
}

#[tokio::test]
async fn decides_a_path_by_whole_components_of_the_granted_prefix() {
    let (_tokens, adapter) = real_adapter().await;
    let write = |p: &str| path("acme", "app", p);

    for granted in ["docs", "docs/x", "docs/x/y.md"] {
        assert_eq!(
            decide(&adapter, &bob(), Action::Write, &write(granted)).await,
            Decision::Allow,
            "{granted}"
        );
    }
    // A sibling that shares the prefix's characters but not its component, and paths outside it.
    for refused in ["docsx/y", "docs-x", "src/main.rs", "x/docs"] {
        assert_eq!(
            decide(&adapter, &bob(), Action::Write, &write(refused)).await,
            Decision::Deny,
            "{refused}"
        );
    }
    // The control: bob reads every path of the repository, so the refusals above are write's.
    assert_eq!(
        decide(&adapter, &bob(), Action::Read, &write("docsx/y")).await,
        Decision::Allow
    );
    assert_eq!(
        decide(&adapter, &alice(), Action::Write, &write("docsx/y")).await,
        Decision::Allow
    );
}

#[tokio::test]
async fn decides_for_the_principal_of_its_issuer_and_subject_together() {
    let (_tokens, adapter) = real_adapter().await;
    let elsewhere = principal_of(
        "https://elsewhere.example",
        alice().principal().identity().subject(),
    );

    assert_eq!(
        decide(&adapter, &alice(), Action::Read, &repository("acme", "app")).await,
        Decision::Allow
    );
    assert_eq!(
        decide(
            &adapter,
            &elsewhere,
            Action::Read,
            &repository("acme", "app")
        )
        .await,
        Decision::Deny
    );
}

#[tokio::test]
async fn fails_where_the_token_endpoint_refuses_an_assertion_signed_with_another_key() {
    let endpoint = TokenEndpoint::start(TEMPLATE).await;
    let decision_point = env("CODEHUB_TEST_AUTHZEN_URL");
    let other = test_support::signer(&test_support::signing_key());

    let refused = adapter_of(&decision_point, &endpoint, other)
        .decide(&alice(), Action::Read, &repository("acme", "app"))
        .await;

    assert!(
        matches!(&refused, Err(AuthorisationError::Backend(_))),
        "{refused:?}"
    );
    assert_eq!(endpoint.refusals(), ["kid"]);
    assert_eq!(endpoint.issued(), 0);
    // The control: the key the endpoint holds gets a token, with which the decision point allows.
    assert_eq!(
        adapter_of(&decision_point, &endpoint, endpoint.signer())
            .decide(&alice(), Action::Read, &repository("acme", "app"))
            .await,
        Ok(Decision::Allow)
    );
    assert_eq!(endpoint.issued(), 1);
}

#[tokio::test]
async fn fails_where_the_decision_point_is_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let endpoint = TokenEndpoint::start(TEMPLATE).await;
    let adapter = adapter_of(&url, &endpoint, endpoint.signer());

    let result = adapter
        .decide(&alice(), Action::Read, &repository("acme", "app"))
        .await;

    assert!(
        matches!(result, Err(AuthorisationError::Backend(_))),
        "{result:?}"
    );
}

/// What a stub answers: a status line and a JSON body.
#[cfg(test)]
type Reply = (&'static str, String);

/// A local server that answers each request through `handler`, given the request as text, and
/// keeps the requests.
#[cfg(test)]
struct Stub {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

#[cfg(test)]
impl Stub {
    async fn start(handler: impl Fn(&str) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&requests);
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let (status, body) = handler(&request);
                kept.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Self { url, requests }
    }

    fn adapter(&self) -> AuthzenAuthorisationDecision {
        AuthzenAuthorisationDecision::new(
            &self.url,
            assertion_tokens(
                &format!("{}/token", self.url),
                &self.url,
                test_support::signer(&test_support::signing_key()),
            ),
            None,
            Duration::from_secs(10),
        )
        .unwrap()
    }

    /// An adapter that sends decisions on many resources as one evaluations request where the
    /// metadata advertises it.
    fn adapter_with_evaluations(&self) -> AuthzenAuthorisationDecision {
        self.adapter().with_access_evaluations(true)
    }

    /// The requests received at `route`, as text.
    fn requests_to(&self, route: &str) -> Vec<String> {
        let prefix = format!("POST {route} ");
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.starts_with(&prefix))
            .cloned()
            .collect()
    }
}

/// One whole HTTP request: the head, and as many body bytes as its content length names.
#[cfg(test)]
async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut received = Vec::new();
    let mut buffer = vec![0; 4096];
    loop {
        let read = socket.read(&mut buffer).await.unwrap();
        received.extend_from_slice(buffer.get(..read).unwrap());
        let text = String::from_utf8_lossy(&received).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .to_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length: ")?.parse().ok())
                .unwrap_or(0);
            if body.len() >= length || read == 0 {
                return text;
            }
        } else if read == 0 {
            return text;
        }
    }
}

/// The JSON body of a request.
#[cfg(test)]
fn body_of(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[cfg(test)]
fn token_reply(token: &str, expires_in: u64) -> Reply {
    (
        "200 OK",
        json!({"access_token": token, "token_type": "Bearer", "expires_in": expires_in})
            .to_string(),
    )
}

#[cfg(test)]
fn decision_reply(decision: bool) -> Reply {
    ("200 OK", json!({"decision": decision}).to_string())
}

/// A stub that issues a numbered token, valid for `expires_in` seconds, and answers every
/// evaluation with `evaluation`.
#[cfg(test)]
async fn stub_with(expires_in: u64, evaluation: Reply) -> Stub {
    let issued = AtomicUsize::new(0);
    Stub::start(move |request| {
        if request.starts_with("POST /token ") {
            let number = issued.fetch_add(1, Ordering::SeqCst) + 1;
            token_reply(&format!("token-{number}"), expires_in)
        } else {
            evaluation.clone()
        }
    })
    .await
}

#[tokio::test]
async fn sends_the_mapped_request_for_each_resource_kind() {
    let stub = stub_with(3600, decision_reply(true)).await;
    let adapter = stub.adapter();
    let subject = principal_of("https://issuer.example", "user-1");

    for (action, resource) in [
        (Action::CreateOrganisation, org("acme")),
        (Action::Read, repository("acme", "app")),
        (Action::Write, path("acme", "app", "docs/guide/a.md")),
        (Action::Run, repository("acme", "app")),
    ] {
        adapter.decide(&subject, action, &resource).await.unwrap();
    }

    let subject_value = json!({
        "type": "principal",
        "id": "user-1",
        "properties": {"issuer": "https://issuer.example"},
    });
    let repository_properties = json!({"organisation": "acme", "repository": "app"});
    let sent: Vec<Value> = stub
        .requests_to("/access/v1/evaluation")
        .iter()
        .map(|request| body_of(request))
        .collect();
    assert_eq!(
        sent,
        vec![
            json!({
                "subject": subject_value,
                "action": {"name": "create_organisation"},
                "resource": {"type": "organisation", "id": "acme"},
            }),
            json!({
                "subject": subject_value,
                "action": {"name": "read"},
                "resource": {
                    "type": "repository",
                    "id": "acme/app",
                    "properties": repository_properties,
                },
            }),
            json!({
                "subject": subject_value,
                "action": {"name": "write"},
                "resource": {
                    "type": "repository",
                    "id": "acme/app",
                    "properties": {
                        "organisation": "acme",
                        "repository": "app",
                        "path": "docs/guide/a.md",
                    },
                },
            }),
            json!({
                "subject": subject_value,
                "action": {"name": "run"},
                "resource": {
                    "type": "repository",
                    "id": "acme/app",
                    "properties": repository_properties,
                },
            }),
        ]
    );
}

#[tokio::test]
async fn names_every_action_on_the_wire() {
    let stub = stub_with(3600, decision_reply(true)).await;
    let adapter = stub.adapter();
    let subject = principal_of("https://issuer.example", "user-1");

    for action in [
        Action::CreateOrganisation,
        Action::CreateRepository,
        Action::AdministerMembers,
        Action::Read,
        Action::Write,
        Action::Run,
        Action::ImagePull,
        Action::ImagePush,
        Action::DeleteOrganisation,
        Action::DeleteRepository,
        Action::Propose,
    ] {
        adapter
            .decide(&subject, action, &org("acme"))
            .await
            .unwrap();
    }

    let names: Vec<String> = stub
        .requests_to("/access/v1/evaluation")
        .iter()
        .map(|request| {
            body_of(request)["action"]["name"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        names,
        [
            "create_organisation",
            "create_repository",
            "administer_members",
            "read",
            "write",
            "run",
            "image_pull",
            "image_push",
            "delete_organisation",
            "delete_repository",
            "propose"
        ]
    );
}

#[tokio::test]
async fn reads_the_decision_member_as_allow_or_deny() {
    let allow = stub_with(3600, decision_reply(true)).await;
    let deny = stub_with(3600, decision_reply(false)).await;
    let subject = principal_of("https://issuer.example", "user-1");

    assert_eq!(
        allow
            .adapter()
            .decide(&subject, Action::Read, &repository("acme", "app"))
            .await,
        Ok(Decision::Allow)
    );
    assert_eq!(
        deny.adapter()
            .decide(&subject, Action::Read, &repository("acme", "app"))
            .await,
        Ok(Decision::Deny)
    );
}

#[tokio::test]
async fn obtains_its_token_by_an_assertion_and_presents_it_as_a_bearer() {
    let stub = stub_with(3600, decision_reply(true)).await;
    let subject = principal_of("https://issuer.example", "user-1");

    stub.adapter()
        .decide(&subject, Action::Read, &repository("acme", "app"))
        .await
        .unwrap();

    let token_requests = stub.requests_to("/token");
    let token_request = token_requests.first().unwrap();
    let (head, form) = token_request.split_once("\r\n\r\n").unwrap();
    assert!(!head.contains("authorization:"), "{token_request}");
    for pair in [
        "grant_type=client_credentials",
        "client_id=codehub-acme",
        "client_assertion_type=urn%3Aietf%3Aparams%3Aoauth%3Aclient-assertion-type%3Ajwt-bearer",
    ] {
        assert!(form.split('&').any(|sent| sent == pair), "{pair}: {form}");
    }
    assert!(
        form.split('&')
            .any(|sent| sent.starts_with("client_assertion=ey")),
        "{form}"
    );
    let evaluations = stub.requests_to("/access/v1/evaluation");
    let evaluation = evaluations.first().unwrap();
    assert!(
        evaluation.contains("authorization: Bearer token-1"),
        "{evaluation}"
    );
}

#[tokio::test]
async fn trusts_only_the_authority_pinned_for_the_decision_point() {
    let decision_authority = Authority::new("decision point");
    let other = Authority::new("other");
    let server = TlsServer::start(&decision_authority.leaf(), |request| {
        let body = if request.starts_with("POST /token ") {
            json!({"access_token": "t", "token_type": "Bearer", "expires_in": 3600})
        } else {
            json!({"decision": true})
        };
        (200, body.to_string())
    })
    .await;
    // The token endpoint is pinned to the same authority, so only the decision call differs.
    let decides = |pinned: &Authority| {
        let pinned_ca = PinnedCa::from_pem(pinned.pem().as_bytes()).unwrap();
        let tokens = Arc::new(
            TokenClient::new(
                &format!("{}/token", server.url),
                None,
                Authentication::PrivateKeyJwt {
                    client_id_template: TEMPLATE.to_owned(),
                    signer: test_support::signer(&test_support::signing_key()),
                    issuer: server.url.clone(),
                },
                Some(&PinnedCa::from_pem(decision_authority.pem().as_bytes()).unwrap()),
                Duration::from_secs(10),
            )
            .unwrap(),
        );
        let adapter = AuthzenAuthorisationDecision::new(
            &server.url,
            tokens,
            Some(&pinned_ca),
            Duration::from_secs(10),
        )
        .unwrap();
        async move {
            let subject = principal_of("https://issuer.example", "user-1");
            adapter
                .decide(&subject, Action::Read, &repository("acme", "app"))
                .await
        }
    };

    // The control: the authority that signed the decision point's certificate.
    assert_eq!(decides(&decision_authority).await, Ok(Decision::Allow));
    assert!(matches!(
        decides(&other).await,
        Err(AuthorisationError::Backend(_))
    ));
}

#[tokio::test]
async fn keeps_its_token_until_it_is_near_its_expiry() {
    let long_lived = stub_with(3600, decision_reply(true)).await;
    // Valid for less than the renewal margin, so every decision renews it.
    let short_lived = stub_with(2, decision_reply(true)).await;
    let subject = principal_of("https://issuer.example", "user-1");
    let resource = repository("acme", "app");

    for stub in [&long_lived, &short_lived] {
        let adapter = stub.adapter();
        adapter
            .decide(&subject, Action::Read, &resource)
            .await
            .unwrap();
        adapter
            .decide(&subject, Action::Read, &resource)
            .await
            .unwrap();
    }

    assert_eq!(long_lived.requests_to("/token").len(), 1);
    assert_eq!(short_lived.requests_to("/token").len(), 2);
    let second = short_lived
        .requests_to("/access/v1/evaluation")
        .pop()
        .unwrap();
    assert!(second.contains("authorization: Bearer token-2"), "{second}");
}

#[tokio::test]
async fn obtains_another_token_and_asks_again_after_a_401() {
    let issued = AtomicUsize::new(0);
    let stub = Stub::start(move |request| {
        if request.starts_with("POST /token ") {
            let number = issued.fetch_add(1, Ordering::SeqCst) + 1;
            token_reply(&format!("token-{number}"), 3600)
        } else if request.contains("authorization: Bearer token-2") {
            decision_reply(true)
        } else {
            ("401 Unauthorized", "{}".to_owned())
        }
    })
    .await;
    let subject = principal_of("https://issuer.example", "user-1");

    let decided = stub
        .adapter()
        .decide(&subject, Action::Read, &repository("acme", "app"))
        .await;

    assert_eq!(decided, Ok(Decision::Allow));
    assert_eq!(stub.requests_to("/token").len(), 2);
    assert_eq!(stub.requests_to("/access/v1/evaluation").len(), 2);
}

#[tokio::test]
async fn fails_where_the_decision_point_keeps_refusing_the_bearer_token() {
    let stub = stub_with(3600, ("401 Unauthorized", "{}".to_owned())).await;
    let subject = principal_of("https://issuer.example", "user-1");

    let decided = stub
        .adapter()
        .decide(&subject, Action::Read, &repository("acme", "app"))
        .await;

    assert!(
        matches!(decided, Err(AuthorisationError::Backend(_))),
        "{decided:?}"
    );
    // One retry only.
    assert_eq!(stub.requests_to("/access/v1/evaluation").len(), 2);
}

#[tokio::test]
async fn fails_on_an_answer_that_is_not_a_decision() {
    let subject = principal_of("https://issuer.example", "user-1");
    let answers = [
        (
            "500 Internal Server Error",
            json!({"decision": true}).to_string(),
        ),
        ("403 Forbidden", json!({"decision": true}).to_string()),
        ("200 OK", json!({"context": {}}).to_string()),
        ("200 OK", json!({"decision": "true"}).to_string()),
        ("200 OK", "not json".to_owned()),
    ];

    for answer in answers {
        let stub = stub_with(3600, answer.clone()).await;
        let decided = stub
            .adapter()
            .decide(&subject, Action::Read, &repository("acme", "app"))
            .await;
        assert!(
            matches!(decided, Err(AuthorisationError::Backend(_))),
            "{answer:?}: {decided:?}"
        );
    }
}

#[tokio::test]
async fn fails_where_the_token_endpoint_issues_no_usable_token() {
    let subject = principal_of("https://issuer.example", "user-1");
    let answers = [
        (
            "401 Unauthorized",
            json!({"error": "invalid_client"}).to_string(),
        ),
        (
            "200 OK",
            json!({"access_token": "t", "token_type": "mac"}).to_string(),
        ),
        ("200 OK", "not json".to_owned()),
    ];

    for answer in answers {
        let stub = Stub::start(move |request| {
            if request.starts_with("POST /token ") {
                answer.clone()
            } else {
                decision_reply(true)
            }
        })
        .await;
        let decided = stub
            .adapter()
            .decide(&subject, Action::Read, &repository("acme", "app"))
            .await;
        assert!(
            matches!(decided, Err(AuthorisationError::Backend(_))),
            "{decided:?}"
        );
        assert!(stub.requests_to("/access/v1/evaluation").is_empty());
    }
}

#[tokio::test]
async fn names_neither_its_token_nor_its_assertion_in_a_failure() {
    let stub = stub_with(3600, ("500 Internal Server Error", "{}".to_owned())).await;
    let subject = principal_of("https://issuer.example", "user-1");

    let Err(AuthorisationError::Backend(text)) = stub
        .adapter()
        .decide(&subject, Action::Read, &repository("acme", "app"))
        .await
    else {
        panic!("expected a backend failure");
    };

    let token_requests = stub.requests_to("/token");
    let assertion = token_requests
        .first()
        .unwrap()
        .split('&')
        .find_map(|pair| pair.strip_prefix("client_assertion="))
        .unwrap();
    assert!(
        !text.contains(assertion) && !text.contains("token-1"),
        "{text}"
    );
}

/// The `host` header of a request, as `<host>:<port>`.
#[cfg(test)]
fn host_of(request: &str) -> String {
    request
        .lines()
        .find_map(|line| {
            line.to_lowercase()
                .strip_prefix("host: ")
                .map(str::to_owned)
        })
        .unwrap()
}

/// Whether the stub allows a resource: where its path ends in `a`.
#[cfg(test)]
fn allowed_by_path_suffix(resource: &Value) -> bool {
    resource["properties"]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with('a'))
}

/// One decision per evaluation in the request body, as `allowed_by_path_suffix` decides it.
#[cfg(test)]
fn answers_each_evaluation(body: &Value) -> Reply {
    let decisions: Vec<Value> = body["evaluations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|evaluation| json!({"decision": allowed_by_path_suffix(&evaluation["resource"])}))
        .collect();
    ("200 OK", json!({"evaluations": decisions}).to_string())
}

/// A stub decision point: it issues a token, serves metadata that advertises its `/evaluations`
/// endpoint or not, answers that endpoint through `evaluations`, and answers the evaluation
/// endpoint as `allowed_by_path_suffix` decides.
#[cfg(test)]
async fn decision_point(advertises_evaluations: bool, evaluations: fn(&Value) -> Reply) -> Stub {
    Stub::start(move |request| {
        if request.starts_with("POST /token ") {
            token_reply("token", 3600)
        } else if request.starts_with("GET /.well-known/authzen-configuration ") {
            let metadata = if advertises_evaluations {
                json!({"access_evaluations_endpoint":
                    format!("http://{}/evaluations", host_of(request))})
            } else {
                json!({})
            };
            ("200 OK", metadata.to_string())
        } else if request.starts_with("POST /evaluations ") {
            evaluations(&body_of(request))
        } else {
            decision_reply(allowed_by_path_suffix(&body_of(request)["resource"]))
        }
    })
    .await
}

/// Three paths of one repository, only the first of which the stub allows.
#[cfg(test)]
fn three_paths() -> Vec<Resource> {
    ["docs/a", "docs/b", "docs/c"]
        .iter()
        .map(|p| path("acme", "app", p))
        .collect()
}

#[cfg(test)]
fn user() -> Caller {
    principal_of("https://issuer.example", "user-1")
}

/// `user-1` with the bot `grn:acme/iam/bot/b`, of the issuer `https://login.example`, acting for
/// it, and an earlier bot nested below.
#[cfg(test)]
fn users_bot() -> Caller {
    let act = Act::from_entries(
        "https://issuer.example",
        [
            ActEntry {
                issuer: Some("https://login.example"),
                subject: "grn:acme/iam/bot/b",
            },
            ActEntry {
                issuer: None,
                subject: "grn:acme/iam/bot/earlier",
            },
        ],
        None,
        None,
    )
    .unwrap()
    .unwrap();
    Caller::acting(user().principal().clone(), act)
}

/// The context a bot's evaluation carries: the outermost actor alone (ADR 0102).
#[cfg(test)]
fn bots_context() -> Value {
    json!({"actor": {
        "type": "bot",
        "id": "grn:acme/iam/bot/b",
        "properties": {"iss": "https://login.example"},
    }})
}

#[tokio::test]
async fn sends_a_bots_call_for_its_principal_with_the_bot_as_context_actor() {
    let stub = stub_with(3600, decision_reply(true)).await;
    let adapter = stub.adapter();

    adapter
        .decide(&users_bot(), Action::Read, &path("acme", "app", "docs/a"))
        .await
        .unwrap();
    adapter
        .decide(&user(), Action::Read, &path("acme", "app", "docs/a"))
        .await
        .unwrap();

    let sent: Vec<Value> = stub
        .requests_to("/access/v1/evaluation")
        .iter()
        .map(|request| body_of(request))
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["subject"], sent[1]["subject"]);
    assert_eq!(sent[0]["context"], bots_context());
    // The control: the principal's own call carries no context.
    assert!(sent[1].get("context").is_none(), "{}", sent[1]);
}

#[tokio::test]
async fn sends_the_bot_as_context_actor_in_every_evaluation_of_a_batch() {
    let stub = decision_point(true, answers_each_evaluation).await;
    let adapter = stub.adapter_with_evaluations();

    adapter
        .decide_all(&users_bot(), Action::Write, &three_paths())
        .await
        .unwrap();

    let sent = body_of(stub.requests_to("/evaluations").first().unwrap());
    let evaluations = sent["evaluations"].as_array().unwrap();
    assert_eq!(evaluations.len(), 3);
    for evaluation in evaluations {
        assert_eq!(evaluation["context"], bots_context());
    }
}

#[cfg(test)]
fn requests_count(stub: &Stub, start: &str) -> usize {
    stub.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.starts_with(start))
        .count()
}

#[tokio::test]
async fn decides_many_resources_in_one_evaluations_request_where_the_metadata_advertises_it() {
    let stub = decision_point(true, answers_each_evaluation).await;
    let adapter = stub.adapter_with_evaluations();
    let resources = three_paths();

    let first = adapter
        .decide_all(&user(), Action::Write, &resources)
        .await
        .unwrap();
    let second = adapter
        .decide_all(&user(), Action::Write, &resources)
        .await
        .unwrap();

    let expected = vec![Decision::Allow, Decision::Deny, Decision::Deny];
    assert_eq!(first, expected);
    assert_eq!(second, expected);
    // One request each time, to the advertised endpoint and to no other, carrying the subject
    // and action once and one evaluation per resource in order.
    assert_eq!(stub.requests_to("/evaluations").len(), 2);
    assert!(stub.requests_to("/access/v1/evaluation").is_empty());
    let sent = body_of(stub.requests_to("/evaluations").first().unwrap());
    assert_eq!(
        sent["subject"],
        json!({
            "type": "principal",
            "id": "user-1",
            "properties": {"issuer": "https://issuer.example"},
        })
    );
    assert_eq!(sent["action"], json!({"name": "write"}));
    let sent_paths: Vec<&str> = sent["evaluations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|evaluation| {
            assert_eq!(evaluation["resource"]["id"], "acme/app");
            evaluation["resource"]["properties"]["path"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(sent_paths, ["docs/a", "docs/b", "docs/c"]);
    // The metadata was read once for the two calls.
    assert_eq!(
        requests_count(&stub, "GET /.well-known/authzen-configuration "),
        1
    );
}

#[tokio::test]
async fn asks_one_evaluation_per_resource_where_the_metadata_does_not_advertise_evaluations() {
    let stub = decision_point(false, answers_each_evaluation).await;

    let decisions = stub
        .adapter_with_evaluations()
        .decide_all(&user(), Action::Write, &three_paths())
        .await
        .unwrap();

    assert_eq!(
        decisions,
        vec![Decision::Allow, Decision::Deny, Decision::Deny]
    );
    assert_eq!(stub.requests_to("/access/v1/evaluation").len(), 3);
    assert!(stub.requests_to("/evaluations").is_empty());
}

#[tokio::test]
async fn asks_one_evaluation_per_resource_by_default_though_the_metadata_advertises_evaluations() {
    let stub = decision_point(true, answers_each_evaluation).await;

    let decisions = stub
        .adapter()
        .decide_all(&user(), Action::Write, &three_paths())
        .await
        .unwrap();

    assert_eq!(
        decisions,
        vec![Decision::Allow, Decision::Deny, Decision::Deny]
    );
    assert_eq!(stub.requests_to("/access/v1/evaluation").len(), 3);
    assert!(stub.requests_to("/evaluations").is_empty());
    // The metadata is not read where the batch is not enabled.
    assert_eq!(
        requests_count(&stub, "GET /.well-known/authzen-configuration "),
        0
    );

    // The control: enabled, the same decision point is asked once, at its evaluations endpoint.
    let enabled = decision_point(true, answers_each_evaluation).await;
    enabled
        .adapter_with_evaluations()
        .decide_all(&user(), Action::Write, &three_paths())
        .await
        .unwrap();
    assert_eq!(enabled.requests_to("/evaluations").len(), 1);
}

#[tokio::test]
async fn decides_a_resource_given_twice_twice_and_none_without_asking() {
    let stub = decision_point(true, answers_each_evaluation).await;
    let adapter = stub.adapter_with_evaluations();
    let a = path("acme", "app", "docs/a");

    let none = adapter.decide_all(&user(), Action::Write, &[]).await;
    assert_eq!(none, Ok(Vec::new()));
    assert!(stub.requests.lock().unwrap().is_empty());

    let twice = adapter
        .decide_all(&user(), Action::Write, &[a.clone(), a])
        .await;
    assert_eq!(twice, Ok(vec![Decision::Allow, Decision::Allow]));
    let sent = body_of(stub.requests_to("/evaluations").first().unwrap());
    assert_eq!(sent["evaluations"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn fails_on_an_evaluations_answer_with_another_number_of_decisions_than_resources() {
    fn decisions(count: usize) -> Reply {
        let evaluations = vec![json!({"decision": true}); count];
        ("200 OK", json!({"evaluations": evaluations}).to_string())
    }
    fn one_decision(_: &Value) -> Reply {
        decisions(1)
    }
    fn four_decisions(_: &Value) -> Reply {
        decisions(4)
    }

    for evaluations in [one_decision, four_decisions] {
        let stub = decision_point(true, evaluations).await;
        let result = stub
            .adapter_with_evaluations()
            .decide_all(&user(), Action::Write, &three_paths())
            .await;
        assert!(
            matches!(&result, Err(AuthorisationError::Backend(message)) if message.contains("3 resources")),
            "{result:?}"
        );
    }

    // The control: an answer with one decision per resource is accepted.
    let stub = decision_point(true, answers_each_evaluation).await;
    assert!(
        stub.adapter_with_evaluations()
            .decide_all(&user(), Action::Write, &three_paths())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn fails_where_the_evaluations_call_fails() {
    fn server_error(_: &Value) -> Reply {
        ("500 Internal Server Error", "{}".to_owned())
    }
    let stub = decision_point(true, server_error).await;

    let result = stub
        .adapter_with_evaluations()
        .decide_all(&user(), Action::Write, &three_paths())
        .await;

    assert!(
        matches!(result, Err(AuthorisationError::Backend(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn reads_the_metadata_again_after_a_failed_read() {
    let metadata_reads = AtomicUsize::new(0);
    let stub = Stub::start(move |request| {
        if request.starts_with("POST /token ") {
            token_reply("token", 3600)
        } else if request.starts_with("GET /.well-known/authzen-configuration ") {
            if metadata_reads.fetch_add(1, Ordering::SeqCst) == 0 {
                ("500 Internal Server Error", "{}".to_owned())
            } else {
                let endpoint = format!("http://{}/evaluations", host_of(request));
                (
                    "200 OK",
                    json!({"access_evaluations_endpoint": endpoint}).to_string(),
                )
            }
        } else if request.starts_with("POST /evaluations ") {
            answers_each_evaluation(&body_of(request))
        } else {
            decision_reply(true)
        }
    })
    .await;
    let adapter = stub.adapter_with_evaluations();
    let resources = three_paths();

    let failed = adapter.decide_all(&user(), Action::Write, &resources).await;
    assert!(
        matches!(failed, Err(AuthorisationError::Backend(_))),
        "{failed:?}"
    );
    // Nothing was asked of the decision point while the metadata was unknown.
    assert!(stub.requests_to("/access/v1/evaluation").is_empty());

    let retried = adapter.decide_all(&user(), Action::Write, &resources).await;
    assert_eq!(
        retried,
        Ok(vec![Decision::Allow, Decision::Deny, Decision::Deny])
    );
    // The second read was kept and used: one evaluations request, no single evaluation.
    assert_eq!(stub.requests_to("/evaluations").len(), 1);
    assert!(stub.requests_to("/access/v1/evaluation").is_empty());
}

#[tokio::test]
async fn denies_the_path_the_policy_denies_among_many_against_the_test_decision_point() {
    let (_tokens, adapter) = real_adapter().await;
    let docs = path("acme", "app", "docs/x");
    let src = path("acme", "app", "src/main.rs");

    let decisions = adapter
        .decide_all(&bob(), Action::Write, &[docs.clone(), src.clone()])
        .await
        .unwrap();

    // Cerbos 0.57.0 answers an evaluations request for resources of one id with the first
    // decision for all of them (ADR 0041), so the default must not send one.
    assert_eq!(decisions, [Decision::Allow, Decision::Deny]);
    let reversed = adapter
        .decide_all(&bob(), Action::Write, &[src, docs.clone()])
        .await
        .unwrap();
    assert_eq!(reversed, [Decision::Deny, Decision::Allow]);
    // The control: the allowed path alone is allowed.
    assert_eq!(
        decide(&adapter, &bob(), Action::Write, &docs).await,
        Decision::Allow
    );
}

/// The whole contents of `acme/app`.
#[cfg(test)]
fn contents() -> Resource {
    Resource::Contents {
        organisation: organisation("acme"),
        name: RepositoryName::from_str("app").unwrap(),
        repository: RepositoryId::new(7),
    }
}

#[tokio::test]
async fn denies_a_repositorys_whole_contents_without_asking() {
    let stub = stub_with(3600, decision_reply(true)).await;
    let adapter = stub.adapter();

    assert_eq!(
        adapter.decide(&user(), Action::Read, &contents()).await,
        Ok(Decision::Deny)
    );
    // Not even a token was asked for.
    assert!(stub.requests.lock().unwrap().is_empty());

    // Control: beside it, a path is asked and allowed.
    let decisions = adapter
        .decide_all(
            &user(),
            Action::Read,
            &[contents(), path("acme", "app", "docs/a")],
        )
        .await;
    assert_eq!(decisions, Ok(vec![Decision::Deny, Decision::Allow]));
    assert_eq!(stub.requests_to("/access/v1/evaluation").len(), 1);
}

/// A path whose second component is not valid UTF-8.
#[cfg(test)]
fn non_utf8_path(organisation: &str) -> Resource {
    Resource::Path {
        organisation: organisation.parse().unwrap(),
        name: "app".parse().unwrap(),
        repository: RepositoryId::new(7),
        path: Path::new(vec![
            Component::new(b"docs".to_vec()).unwrap(),
            Component::new(vec![0xff, b'a']).unwrap(),
        ])
        .unwrap(),
    }
}

#[tokio::test]
async fn denies_a_path_that_is_not_utf8_without_asking() {
    let stub = stub_with(3600, decision_reply(true)).await;
    let adapter = stub.adapter();

    for action in [Action::Read, Action::Write] {
        assert_eq!(
            adapter
                .decide(&user(), action, &non_utf8_path("acme"))
                .await,
            Ok(Decision::Deny)
        );
    }
    // Not even a token was asked for.
    assert!(stub.requests.lock().unwrap().is_empty());

    // Among others, only the paths that are text are asked, and the answers keep the order of
    // the call; a path of non-ASCII text is sent as it is.
    let decisions = adapter
        .decide_all(
            &user(),
            Action::Write,
            &[
                non_utf8_path("acme"),
                path("acme", "app", "docs/a"),
                path("acme", "app", "é/a"),
                non_utf8_path("acme"),
            ],
        )
        .await;
    assert_eq!(
        decisions,
        Ok(vec![
            Decision::Deny,
            Decision::Allow,
            Decision::Allow,
            Decision::Deny
        ])
    );
    let paths: Vec<String> = stub
        .requests_to("/access/v1/evaluation")
        .iter()
        .map(|request| {
            body_of(request)["resource"]["properties"]["path"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(paths, ["docs/a", "é/a"]);
}

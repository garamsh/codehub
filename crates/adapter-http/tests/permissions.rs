//! The routes of teams, public repositories and proposal refs (ADR 0105).

#[cfg(test)]
pub mod common;

use std::collections::BTreeSet;

use app::domain::checks::check::{CheckDefinition, Command, Timeout};
use app::domain::store::path::{Path, Prefix};
use axum::http::{Method, StatusCode};
use common::Api;
use serde_json::json;

#[tokio::test]
async fn a_team_grant_given_over_the_api_lets_its_member_read() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "d", "src/a.txt", "one\n").await;
    api.land(&ada, "acme", "d").await;
    let file = "/v1/orgs/acme/repos/app/files/src/a.txt";
    let member = api
        .put(
            "/v1/orgs/acme/members",
            &ada,
            json!({"principal": api.principal_id("bob").await, "role": "member"}),
        )
        .await;
    assert_eq!(member.status, StatusCode::NO_CONTENT, "{}", member.body);
    // Control: a member with no grant does not see the repository.
    assert_eq!(api.get(file, &bob).await.status, StatusCode::NOT_FOUND);

    let created = api
        .send(Method::PUT, "/v1/orgs/acme/teams/web", Some(&ada), None)
        .await;
    assert_eq!(created.status, StatusCode::NO_CONTENT, "{}", created.body);
    let joined = api
        .put(
            "/v1/orgs/acme/teams/web/members",
            &ada,
            json!({"principal": api.principal_id("bob").await}),
        )
        .await;
    assert_eq!(joined.status, StatusCode::NO_CONTENT, "{}", joined.body);
    let granted = api
        .put(
            "/v1/orgs/acme/repos/app/teams/web/grants",
            &ada,
            json!({"prefix": "src", "access": "read"}),
        )
        .await;
    assert_eq!(granted.status, StatusCode::NO_CONTENT, "{}", granted.body);

    assert_eq!(api.get(file, &bob).await.status, StatusCode::OK);
    // A team the organisation does not have is 404, and a member may not administer teams.
    let missing = api
        .put(
            "/v1/orgs/acme/teams/ops/members",
            &ada,
            json!({"principal": api.principal_id("bob").await}),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    let refused = api
        .send(Method::PUT, "/v1/orgs/acme/teams/ops", Some(&bob), None)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
}

#[tokio::test]
async fn a_public_repository_is_read_by_a_principal_that_is_no_member() {
    let api = Api::new();
    let ada = api.token("ada");
    let eve = api.token("eve");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "d", "a.txt", "one\n").await;
    api.land(&ada, "acme", "d").await;
    let file = "/v1/orgs/acme/repos/app/files/a.txt";
    let public = "/v1/orgs/acme/repos/app/public";
    assert_eq!(api.get(file, &eve).await.status, StatusCode::NOT_FOUND);

    let made = api.send(Method::PUT, public, Some(&ada), None).await;
    assert_eq!(made.status, StatusCode::NO_CONTENT, "{}", made.body);
    assert_eq!(api.get(file, &eve).await.status, StatusCode::OK);

    let unmade = api.send(Method::DELETE, public, Some(&ada), None).await;
    assert_eq!(unmade.status, StatusCode::NO_CONTENT, "{}", unmade.body);
    assert_eq!(api.get(file, &eve).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn creates_lists_and_deletes_a_proposal_ref_of_a_draft() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "seed", "a.txt", "one\n").await;
    let landed = api.land(&ada, "acme", "seed").await;
    let main = landed.body["changeset"].as_str().unwrap().to_owned();
    api.stage(&ada, "acme", "fix", "a.txt", "two\n").await;
    let uri = "/v1/orgs/acme/repos/app/refs/proposal/fix/one";

    let created = api
        .put(uri, &ada, json!({"draft": "fix", "message": "fix it"}))
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let proposed = created.body["changeset"].as_str().unwrap().to_owned();
    assert_eq!(created.body["name"], "proposal/fix/one");
    assert_ne!(proposed, main);
    let listed = api.get("/v1/orgs/acme/repos/app/refs", &ada).await;
    assert_eq!(
        listed.body,
        json!({"refs": [
            {"name": "main", "changeset": main},
            {"name": "last-green", "changeset": main},
            {"name": "proposal/fix/one", "changeset": proposed},
        ]})
    );
    // Created again, it is not as expected.
    let again = api.put(uri, &ada, json!({"draft": "fix"})).await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);

    let deleted = api
        .send(
            Method::DELETE,
            &format!("{uri}?expected={proposed}"),
            Some(&ada),
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    let gone = api
        .send(
            Method::DELETE,
            &format!("{uri}?expected={proposed}"),
            Some(&ada),
            None,
        )
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
}

#[tokio::test]
async fn lists_proposals_by_name_a_page_at_a_time_with_what_each_changes() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "seed", "a.txt", "one\n").await;
    api.land(&ada, "acme", "seed").await;
    let mut proposed = Vec::new();
    for (name, content) in [("fix/one", "two\nthree\n"), ("fix/two", "one\nmore\n")] {
        let draft = name.replace('/', "-");
        api.stage(&ada, "acme", &draft, "a.txt", content).await;
        let created = api
            .put(
                &format!("/v1/orgs/acme/repos/app/refs/proposal/{name}"),
                &ada,
                json!({"draft": draft, "message": "try"}),
            )
            .await;
        proposed.push(created.body["changeset"].as_str().unwrap().to_owned());
    }

    let first = api
        .get("/v1/orgs/acme/repos/app/proposals?limit=1", &ada)
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let one = &first.body["proposals"][0];
    assert_eq!(
        first.body,
        json!({"proposals": [{
            "name": "fix/one",
            "changeset": proposed[0],
            "author": "https://id.test ada",
            "actor": null,
            "timestamp": one["timestamp"],
            "message": "try",
            "files": 1,
            "added": 2,
            "removed": 1,
            "conflicts": [],
        }], "next": "fix/one"})
    );
    let rest = api
        .get("/v1/orgs/acme/repos/app/proposals?cursor=fix/one", &ada)
        .await;
    assert_eq!(rest.body["proposals"][0]["name"], "fix/two");
    assert_eq!(rest.body["proposals"][0]["changeset"], proposed[1].as_str());
    assert_eq!(rest.body["next"], serde_json::Value::Null);
    for limit in ["0", "21"] {
        let uri = format!("/v1/orgs/acme/repos/app/proposals?limit={limit}");
        let refused = api.get(&uri, &ada).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{limit}");
    }
}

#[tokio::test]
async fn plans_a_proposal_and_answers_a_null_outcome_for_a_check_read_in_part() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    let checks = api.checks_file(&[("lint", &[])]);
    api.stage(&ada, "acme", "seed", ".codehub/checks.toml", &checks)
        .await;
    // `unit` of `src` needs the root's `lint`, which reads the whole repository.
    let mut unit = CheckDefinition::new(
        "unit".parse().unwrap(),
        Command::new("true").unwrap(),
        BTreeSet::new(),
        true,
        Timeout::new(60).unwrap(),
    );
    unit.folder = Prefix::from("src".parse::<Path>().unwrap());
    unit.needs = vec!["//:lint".parse().unwrap()];
    api.stores.definitions.teach("unit", Ok(vec![unit]));
    api.stage(&ada, "acme", "seed", "src/.codehub/checks.toml", "unit")
        .await;
    api.stage(&ada, "acme", "seed", "src/a.txt", "one\n").await;
    api.land(&ada, "acme", "seed").await;
    api.stage(&ada, "acme", "d", "src/a.txt", "two\n").await;
    let created = api
        .put(
            "/v1/orgs/acme/repos/app/refs/proposal/fix/one",
            &ada,
            json!({"draft": "d", "message": "try"}),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let member = api
        .put(
            "/v1/orgs/acme/members",
            &ada,
            json!({"principal": api.principal_id("bob").await, "role": "member"}),
        )
        .await;
    assert_eq!(member.status, StatusCode::NO_CONTENT, "{}", member.body);
    let granted = api
        .put(
            "/v1/orgs/acme/repos/app/grants",
            &ada,
            json!({"principal": api.principal_id("bob").await, "prefix": "src", "access": "read"}),
        )
        .await;
    assert_eq!(granted.status, StatusCode::NO_CONTENT, "{}", granted.body);

    let uri = "/v1/orgs/acme/repos/app/proposals/plan?name=fix%2Fone";
    let whole = api.get(uri, &ada).await;
    assert_eq!(whole.status, StatusCode::OK, "{}", whole.body);
    assert_eq!(
        whole.body["checks"][1]["name"], "src:unit",
        "{}",
        whole.body
    );
    assert_eq!(whole.body["checks"][1]["outcome"], "run");
    let part = api.get(uri, &bob).await;
    assert_eq!(part.status, StatusCode::OK, "{}", part.body);
    assert_eq!(
        part.body,
        json!({"checks": [{
            "name": "src:unit",
            "blocking": true,
            "inputs": whole.body["checks"][1]["inputs"],
            "outcome": null,
            "reasons": [],
        }]})
    );
    let route = "/v1/orgs/acme/repos/app/proposals/plan";
    let missing = api.get(&format!("{route}?name=none"), &ada).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    // A principal that may not read the repository is told nothing of which proposals there are.
    let eve = api.token("eve");
    for name in ["fix%2Fone", "none"] {
        let hidden = api.get(&format!("{route}?name={name}"), &eve).await;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    }
    for query in ["", "?name=", "?name=fix%2Fone&name=none"] {
        let refused = api.get(&format!("{route}{query}"), &ada).await;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{query} {}",
            refused.body
        );
    }
}

#[tokio::test]
async fn lists_members_teams_and_grants_to_an_admin() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    let id = api.principal_id("bob").await;
    let member = api
        .put(
            "/v1/orgs/acme/members",
            &ada,
            json!({"principal": id, "role": "member"}),
        )
        .await;
    assert_eq!(member.status, StatusCode::NO_CONTENT, "{}", member.body);
    let created = api
        .send(Method::PUT, "/v1/orgs/acme/teams/web", Some(&ada), None)
        .await;
    assert_eq!(created.status, StatusCode::NO_CONTENT, "{}", created.body);
    for (uri, body) in [
        ("/v1/orgs/acme/teams/web/members", json!({"principal": id})),
        (
            "/v1/orgs/acme/repos/app/grants",
            json!({"principal": id, "prefix": "src", "access": "read"}),
        ),
        (
            "/v1/orgs/acme/repos/app/teams/web/grants",
            json!({"prefix": "", "access": "image_pull"}),
        ),
    ] {
        let done = api.put(uri, &ada, body).await;
        assert_eq!(done.status, StatusCode::NO_CONTENT, "{uri} {}", done.body);
    }

    let members = api.get("/v1/orgs/acme/members", &ada).await;
    assert_eq!(members.status, StatusCode::OK, "{}", members.body);
    let listed = members.body["members"].as_array().unwrap();
    let bob_listed = listed
        .iter()
        .find(|member| member["principal"] == id.as_str())
        .unwrap();
    assert_eq!(bob_listed["role"], "member");
    let identity = &bob_listed["identities"][0];
    assert_eq!(identity["subject"], "bob");
    assert!(identity["issuer"].is_string(), "{identity}");
    assert_eq!(members.body["next"], json!(null));

    let teams = api.get("/v1/orgs/acme/teams", &ada).await;
    assert_eq!(
        teams.body,
        json!({"teams": [{"name": "web", "members": 1}], "next": null})
    );

    let of_team = api.get("/v1/orgs/acme/teams/web/members", &ada).await;
    assert_eq!(of_team.status, StatusCode::OK, "{}", of_team.body);
    assert_eq!(of_team.body, json!({"members": [bob_listed], "next": null}));
    let unknown = api.get("/v1/orgs/acme/teams/ops/members", &ada).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);

    let grants = "/v1/orgs/acme/repos/app/grants";
    let first = api.get(&format!("{grants}?limit=1"), &ada).await;
    assert_eq!(
        first.body["holders"],
        json!([{
            "principal": id,
            "identities": bob_listed["identities"],
            "grants": [{"prefix": "src", "access": "read"}],
        }])
    );
    let next = first.body["next"].as_str().unwrap();
    let rest = api
        .get(&format!("{grants}?limit=1&cursor={next}"), &ada)
        .await;
    assert_eq!(
        rest.body,
        json!({
            "holders": [{
                "team": "web",
                "members": 1,
                "grants": [{"prefix": "", "access": "image_pull"}],
            }],
            "next": null,
        })
    );
    let garbled = api.get(&format!("{grants}?cursor=%21"), &ada).await;
    assert_eq!(garbled.status, StatusCode::BAD_REQUEST, "{}", garbled.body);

    // One outside the organisation is told nothing of which teams there are.
    let eve = api.token("eve");
    for team in ["web", "ops"] {
        let uri = format!("/v1/orgs/acme/teams/{team}/members");
        let refused = api.get(&uri, &eve).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{uri} {}",
            refused.body
        );
    }

    for uri in [
        "/v1/orgs/acme/members",
        "/v1/orgs/acme/teams",
        "/v1/orgs/acme/teams/web/members",
        grants,
    ] {
        let refused = api.get(uri, &bob).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{uri} {}",
            refused.body
        );
    }
}

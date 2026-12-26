//! The party acting for a principal, read from the token's `act` (ADR 0101): a bot's call is its
//! owner's, and the workspace it opens, the run it starts and the changeset it lands or proposes
//! record the bot beside the owner, while the owner's own calls record none.

use std::collections::BTreeSet;

use app::domain::checks::check::Command;
use app::domain::ledger::proposal::ProposalName;
use app::domain::organisation::actor::Actor;
use app::port::driven::ledger::changeset_log::ChangesetLog;
use app::port::driving::checks::runs::{Runs, StartRun};
use app::port::driving::workspaces::source_control::{Landing, SourceControl};

use crate::contract::runner_deployment::RunnerDeployment;
use crate::contract::{Deployment, draft};

/// The bot the scenarios act with: a GRN of the shape ADR 0100 gives a bot's id.
pub const BOT: &str = "grn:root/iam/bot/0193f1d4-7c4e-7b2a-9d61-3f0c2a8e5b17";

/// The bot as the scenarios' deployment issues it: its id in the issuer of the owner's token.
fn bot_actor() -> Actor {
    Actor::new("https://id.test", BOT).unwrap()
}

/// A bot's token authenticates as its owner's principal, the bot and the device beside it; the
/// owner's own token authenticates to the same principal with no actor.
pub async fn a_bots_call_is_its_owners_principal_with_the_bot_beside_it<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;

    let bot = harness.bot("ada", BOT).await;

    assert_eq!(bot.principal(), ada.principal());
    assert_eq!(bot.actor(), Some(&bot_actor()));
    let act = bot.act().unwrap();
    assert!(act.chain().is_empty());
    assert_eq!(act.device(), Some("grn:root/iam/device/d1"));
    assert_eq!(ada.actor(), None);
    assert_eq!(
        bot.author().to_string(),
        format!("https://id.test ada (bot {BOT})")
    );
    assert_eq!(ada.author().to_string(), "https://id.test ada");
}

/// A workspace a bot opens, or stages into first, records the bot as who opened it, and keeps it
/// when its owner opens it again; one the owner opens records none.
pub async fn a_workspace_a_bot_opens_records_the_bot<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bot = harness.bot("ada", BOT).await;
    let repo = harness.repository(&ada, "acme").await;
    let source = harness.source_control();

    let opened = source
        .open_workspace(&bot, repo.id, &draft("by-bot"))
        .await
        .unwrap();
    repo.stage(&bot, &draft("staged"), &[("a", "a")]).await;

    assert_eq!(opened.actor, Some(bot_actor()));
    let again = source
        .open_workspace(&ada, repo.id, &draft("by-bot"))
        .await
        .unwrap();
    assert_eq!(again.instance, opened.instance);
    assert_eq!(again.actor, Some(bot_actor()));
    let staged = source
        .workspace(&ada, repo.id, &draft("staged"))
        .await
        .unwrap();
    assert_eq!(staged.actor, Some(bot_actor()));
    // The control: the owner's own workspace, opened and staged into, records no actor.
    let own = source
        .open_workspace(&ada, repo.id, &draft("own"))
        .await
        .unwrap();
    assert_eq!(own.actor, None);
    repo.stage(&ada, &draft("own-staged"), &[("a", "a")]).await;
    let own_staged = source
        .workspace(&bot, repo.id, &draft("own-staged"))
        .await
        .unwrap();
    assert_eq!(own_staged.actor, None);
}

/// A run a bot starts records the bot as who started it, as the queue reads it back; a run its
/// owner starts records none.
pub async fn a_run_a_bot_starts_records_the_bot<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bot = harness.bot("ada", BOT).await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("src/a", "a")]).await;
    repo.stage(&ada, &draft("own"), &[("src/a", "a")]).await;
    let request = StartRun {
        command: Command::new("make").unwrap(),
        prefix: None,
        add: BTreeSet::new(),
        outputs: BTreeSet::new(),
    };
    let runs = harness.assembly().runs();

    let started = runs
        .start(&bot, repo.id, &draft("work"), request.clone())
        .await
        .unwrap();

    assert_eq!(started.request.principal, ada.principal().id());
    assert_eq!(started.request.actor, Some(bot_actor()));
    let read = runs.get(&ada, repo.id, started.id).await.unwrap();
    assert_eq!(read.request.actor, Some(bot_actor()));
    // The control: the owner's own run records no actor.
    let own = runs
        .start(&ada, repo.id, &draft("own"), request)
        .await
        .unwrap();
    assert_eq!(own.request.actor, None);
    let read = runs.get(&bot, repo.id, own.id).await.unwrap();
    assert_eq!(read.request.actor, None);
}

/// A changeset a bot lands names the bot after its owner's identity in its author text; one the
/// owner lands names the owner alone.
pub async fn a_changeset_a_bot_lands_names_the_bot_in_its_author<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bot = harness.bot("ada", BOT).await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&bot, &draft("work"), &[("a", "a")]).await;

    let landed = repo.land(&bot, &draft("work"), "by the bot").await.unwrap();

    let changeset = harness.log().get(repo.id, landed).await.unwrap();
    assert_eq!(changeset.author, format!("https://id.test ada (bot {BOT})"));
    // The control: the owner's own landing.
    repo.stage(&ada, &draft("own"), &[("b", "b")]).await;
    let own = repo.land(&ada, &draft("own"), "by ada").await.unwrap();
    let changeset = harness.log().get(repo.id, own).await.unwrap();
    assert_eq!(changeset.author, "https://id.test ada");
}

/// A changeset a bot proposes names the bot after its owner's identity in its author text; one the
/// owner proposes names the owner alone.
pub async fn a_changeset_a_bot_proposes_names_the_bot_in_its_author<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bot = harness.bot("ada", BOT).await;
    let repo = harness.repository(&ada, "acme").await;
    let source = harness.source_control();
    let landing = Landing {
        message: "proposed".to_owned(),
        timestamp: 0,
    };
    repo.stage(&bot, &draft("work"), &[("a", "a")]).await;

    let proposed = source
        .put_proposal_ref(
            &bot,
            repo.id,
            &"by-bot".parse::<ProposalName>().unwrap(),
            &draft("work"),
            None,
            landing.clone(),
        )
        .await
        .unwrap();

    let changeset = harness.log().get(repo.id, proposed).await.unwrap();
    assert_eq!(changeset.author, format!("https://id.test ada (bot {BOT})"));
    // The control: the owner's own proposal.
    repo.stage(&ada, &draft("own"), &[("b", "b")]).await;
    let own = source
        .put_proposal_ref(
            &ada,
            repo.id,
            &"by-ada".parse::<ProposalName>().unwrap(),
            &draft("own"),
            None,
            landing,
        )
        .await
        .unwrap();
    let changeset = harness.log().get(repo.id, own).await.unwrap();
    assert_eq!(changeset.author, "https://id.test ada");
}

# ADR 0099: Events are CloudEvents 1.0 in structured mode, typed `codehub.<resource>.<action>.v1`, and the first release fixes one: a release created

> Status: accepted
> Date: 2026-12-20

Append-only: once merged, the body below is not rewritten. A fact later found wrong is corrected in an appended note, not edited out; a revised decision is a new ADR that supersedes this one.

## Context

codehub tells nothing outside it what happened, except repository creation and deletion to garam through the directory-change port (ADR 0044). Issue #437 (decision of 2026-12-16) joins codehub to the outside by OIDC for who, its own authorisation or AuthZEN for whether, HTTP and `ch` for work, and CloudEvents for what happened (issue #435). It sets the rules an event follows: it says only what happened and where, a receiver reads the content with its own permissions, and an event is not a command. Issue #435 holds the general events, JUnit and SARIF for the next release. Issue #447 (item 11) fixes the envelope and one event for the first release: a release, whose refs ADR 0074 defines.

Alternatives not taken:

- **A payload of codehub's own** with no envelope standard. Every receiver would parse a format only codehub writes.
- **CloudEvents binary mode**, the attributes in transport headers. The event would not survive being stored or passed on apart from its transport.
- **The whole event catalogue now.** It is issue #435's, in the next release.

## Decision

- **An event is a CloudEvents 1.0 event in structured content mode**: the attributes and the data in one JSON document.
- **Its `type` is `codehub.<resource>.<action>.v1`.** A change of an event's meaning is a new version suffix.
- **The first release fixes one event, `codehub.release.created.v1`**, emitted when a release ref is created (ADR 0074).
- **An event carries what happened and where, and no content** (issue #437): the release event names the organisation, the repository, the release ref and the changeset it points at. A receiver reads anything more through the API with its own permissions.
- **An event is not a command.** What a receiver does with it is the receiver's, and codehub expects no answer.
- **Not decided here**, and raised on issue #447 as an open question in `interfaces.md`: how an event is delivered, and the form of its `source`.
- Other events, and JUnit and SARIF results, are issue #435's.

## Consequences

- A receiver of the release event works with any CloudEvents library, and garam can wake a bot from it without codehub knowing garam (issue #437).
- The type name and the data's fields are a published format; the `.v1` suffix is what moves when either changes meaning.
- A receiver needs a principal with `read` on the repository to act on a release, since the event carries no content.
- The event is defined before it can be delivered; the release event reaches no one until delivery is decided and built.

## Signs the decision was wrong

- Receivers need content in the event to act, such as the release's file list, and fetch it on every event.
- Event types multiply by versions faster than by resources and actions, so the suffix carries changes a field would have.
- A receiver cannot tell a release created from one moved, and the one event is not enough for what the first release uses it for.

//! A landing's fourth step (ADR 0115, "A landing"): the change, the version and the move it
//! records, written from what its first step read. The ledger writes them only where each thing
//! they rest on is still as it was read, so their numbers and digests are known before the call.

use std::collections::{BTreeMap, BTreeSet};

use super::body::{Body, Grant, Permissions, Used};
use super::canonical::{Object, Value};
use super::digest::{CommitName, EditsDigest, RecordDigest};
use super::field::{Count, FieldError, Id, Text, Time};
use super::record::{
    ChangeGeneration, ChangeRecord, Commit, Header, How, Made, MoveRecord, NewChange, NewMove,
    NewVersion, Recorded, RefPosition, VersionRecord, VersionRef,
};
use super::who::{CODEHUB, Who};

/// The name of the ref every landing moves.
pub const MAIN: &str = "main";

/// The version of the meaning a landing is judged by: `write` on every path it changes
/// (ADR 0021), and no rule.
pub const JUDGE: Count = Count::ONE;

/// One opening of a workspace, and the version of it a landing takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    /// Its name.
    pub name: Text,
    /// Which opening of the name.
    pub instance: Count,
    /// Which version of the opening.
    pub version: Count,
}

/// What a landing attempt is of: a workspace of its principal, or none for a revert codehub makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Work {
    /// The repository.
    pub repository: Count,
    /// The workspace.
    pub draft: Option<Draft>,
    /// The landing it undoes, for a revert.
    pub undoes: Option<RefPosition>,
}

impl Work {
    /// The digest kept with the attempt. The commit is made by the server and is another when
    /// `main` has moved, so it is not in it.
    #[must_use]
    pub fn request(&self) -> RecordDigest {
        let mut object = Object::new();
        object.set("repository", self.repository.value());
        object.set("ref", Value::Text(MAIN.to_owned()));
        if let Some(draft) = &self.draft {
            draft.name.set_in(&mut object, "draft");
            object.set("instance", draft.instance.value());
            object.set("version", draft.version.value());
        }
        object.set_some("undoes", self.undoes.as_ref().map(RefPosition::value));
        RecordDigest::of(&Value::Object(object))
    }

    /// Whether an attempt at `self` asked again for `other` is the same landing: the same opening
    /// of a workspace, whatever was recorded in it since, and the same landing undone.
    #[must_use]
    pub fn is_same_landing(&self, other: &Self) -> bool {
        let opening = |work: &Self| {
            work.draft
                .as_ref()
                .map(|draft| (draft.name.clone(), draft.instance))
        };
        self.repository == other.repository
            && opening(self) == opening(other)
            && self.undoes == other.undoes
    }
}

/// What an attempt that landed did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    /// What it was of.
    pub work: Work,
    /// The commit `main` was moved to.
    pub name: CommitName,
    /// The position of the move on `main`.
    pub position: Count,
    /// The change and the version of it that arrived.
    pub arrived: VersionRef,
}

/// The term, and the database's timeline it was taken in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Term {
    /// The term.
    pub term: Count,
    /// The timeline.
    pub timeline: Count,
}

/// The last move recorded of a ref.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastMove {
    /// Its position.
    pub position: Count,
    /// Where the ref pointed after it.
    pub after: Option<Commit>,
    /// Its digest.
    pub digest: RecordDigest,
}

/// What a principal holds in a repository, by the newest copy of permissions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    /// The number of the copy: 0 where nothing has changed since the numbers began (ADR 0128).
    pub copy: Count,
    /// Whether it is an administrator of the organisation.
    pub admin: bool,
    /// Its own grants of `write` in the repository, and those of the teams it is in.
    pub grants: BTreeSet<Grant>,
}

/// What a landing's first step read, in one snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grounds {
    /// What the attempt did, where it landed before.
    pub landed: Option<Landed>,
    /// The term.
    pub term: Term,
    /// The database's time.
    pub now: Time,
    /// Where `main` points.
    pub main: Option<CommitName>,
    /// The last move of `main` recorded.
    pub last: Option<LastMove>,
    /// The position of the repository's rules, none where it has none.
    pub rules: Option<Count>,
    /// A number no change has.
    pub change: Count,
    /// What the principal holds, nothing for codehub itself.
    pub held: Held,
}

/// A landing judged and in the store, ready to be recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landing {
    /// What it is of.
    pub work: Work,
    /// What it was judged on.
    pub grounds: Grounds,
    /// Who asked for it, and owns the change.
    pub who: Who,
    /// Where `main` points, with its digest.
    pub before: Option<Commit>,
    /// The commit to land.
    pub after: Commit,
    /// The digest of what it changes.
    pub edits: Option<EditsDigest>,
    /// How the commit was made.
    pub made: Made,
    /// The permissions it uses.
    pub used: Used,
    /// The random bytes kept with the body that holds them.
    pub salt: [u8; 32],
    /// The organisation whose permissions they are.
    pub organisation: Text,
    /// When the oldest of an outside's answers among them is past its limit, where they are an
    /// outside's.
    pub answers_until: Option<Time>,
    /// When the store's hold on the commit ends.
    pub held_until: Time,
}

/// The records of one landing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Records {
    /// The move that stands for what moved `main` without a record since the last one: a server
    /// that writes none, or an import. Nobody judged it, so it says no rules, judge or
    /// permissions.
    pub unrecorded: Option<Recorded<MoveRecord>>,
    /// The change.
    pub change: Recorded<ChangeRecord>,
    /// Its one version.
    pub version: Recorded<VersionRecord>,
    /// The move.
    pub movement: Recorded<MoveRecord>,
    /// The body of the permissions used.
    pub used: Body,
}

/// A move of `main` with nothing said beyond who asked and where from and to.
fn bare(header: Header, before: Option<Commit>, after: Option<Commit>) -> NewMove {
    NewMove {
        header,
        reference: Text::from(MAIN),
        before,
        after,
        arrived: BTreeSet::new(),
        left: BTreeSet::new(),
        undoes: None,
        carried_by: None,
        rules: None,
        judge: None,
        filled: BTreeMap::new(),
        generations: BTreeSet::new(),
        edits_read: BTreeSet::new(),
        refs: BTreeSet::new(),
        used: None,
    }
}

impl Landing {
    /// The records of the landing, where `first` is the first version that has its edits, and the
    /// landing's own where it is none.
    ///
    /// # Errors
    ///
    /// [`FieldError`] where a count would reach 2^53.
    pub fn records(&self, first: Option<VersionRef>) -> Result<Records, FieldError> {
        let grounds = &self.grounds;
        let term = grounds.term.term;
        let by = |who: Who| Header {
            repository: self.work.repository,
            at: grounds.now,
            who,
        };
        let recorded = grounds.last.and_then(|last| last.after);
        let mut last = grounds.last.map(|last| (last.position, last.digest));
        let unrecorded = if recorded == self.before {
            None
        } else {
            let movement = Recorded::new(MoveRecord {
                term,
                position: next(last)?,
                previous: last.map(|(_, digest)| digest),
                given: bare(by(Who::principal(CODEHUB)), recorded, self.before),
            });
            last = Some((movement.record.position, movement.digest));
            Some(movement)
        };
        let version = VersionRef {
            change: grounds.change,
            version: Count::ONE,
        };
        let used = Body::new(self.salt, self.used.bytes());
        let movement = Recorded::new(MoveRecord {
            term,
            position: next(last)?,
            previous: last.map(|(_, digest)| digest),
            given: NewMove {
                arrived: BTreeSet::from([version]),
                undoes: self.work.undoes.clone(),
                rules: grounds.rules,
                judge: Some(JUDGE),
                generations: BTreeSet::from([ChangeGeneration {
                    change: grounds.change,
                    generation: Count::ONE,
                }]),
                used: Some(used.digest()),
                ..bare(by(self.who.clone()), self.before, Some(self.after))
            },
        });
        Ok(Records {
            unrecorded,
            change: Recorded::new(ChangeRecord {
                term,
                change: grounds.change,
                given: NewChange {
                    header: by(self.who.clone()),
                    owner: self.who.principal,
                },
            }),
            version: Recorded::new(VersionRecord {
                term,
                generation: Count::ONE,
                version: Count::ONE,
                first: self.edits.map(|_| first.unwrap_or(version)),
                given: NewVersion {
                    header: by(self.who.clone()),
                    change: grounds.change,
                    name: self.after.name,
                    digest: self.after.digest,
                    edits: self.edits,
                    made: self.made.clone(),
                    from: None,
                },
            }),
            movement,
            used,
        })
    }

    /// Whether the landing says whose permissions it uses: a revert codehub makes by itself uses
    /// nobody's, and every other landing names some (ADR 0128), which one that changes no path does not.
    #[must_use]
    pub fn names_permissions(&self) -> bool {
        let codehub = self.who.principal == CODEHUB;
        match &self.used.permissions {
            Permissions::Nobodys => codehub && self.made.how == How::Revert.into(),
            Permissions::Questions(questions) => !codehub && !questions.is_empty(),
            Permissions::Grants { grants, .. } => !codehub && !grants.is_empty(),
        }
    }
}

/// The position after `last`, and the first where there is none.
fn next(last: Option<(Count, RecordDigest)>) -> Result<Count, FieldError> {
    last.map_or(Ok(Count::ONE), |(position, _)| position.next())
}

impl Held {
    /// What allows `principal` to write each of `paths`, or the paths nothing does. An
    /// administrator's role is named alone; otherwise each path names the first grant, in their
    /// order, that covers it, so the same input gives the same bytes (ADR 0128).
    ///
    /// # Errors
    ///
    /// The paths it may not write.
    pub fn writing<'a>(
        &self,
        principal: Id,
        paths: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<Used, BTreeSet<Text>> {
        let mut used = Used {
            paths: BTreeSet::new(),
            permissions: Permissions::Nobodys,
        };
        let mut grants = BTreeSet::new();
        let mut denied = BTreeSet::new();
        if self.admin {
            grants.insert(Grant::admin(principal));
        }
        for path in paths {
            used.paths.insert(Text::new(path.to_vec()));
            if self.admin {
                continue;
            }
            if let Some(grant) = self.grants.iter().find(|grant| grant.covers(path)) {
                grants.insert(grant.clone());
            } else {
                denied.insert(Text::new(path.to_vec()));
            }
        }
        if !denied.is_empty() {
            return Err(denied);
        }
        used.permissions = Permissions::Grants {
            copy: self.copy,
            grants,
        };
        Ok(used)
    }
}

#[cfg(test)]
mod tests {
    use super::super::body::Holder;
    use super::*;

    fn principal() -> Id {
        "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap()
    }

    fn grant(team: Option<&str>, prefix: &str) -> Grant {
        Grant {
            holder: team.map_or(Holder::Principal(principal()), |team| {
                Holder::Team(Text::from(team))
            }),
            action: Text::from("write"),
            prefix: Text::from(prefix),
        }
    }

    fn held<const N: usize>(admin: bool, grants: [Grant; N]) -> Held {
        Held {
            copy: Count::ONE,
            admin,
            grants: BTreeSet::from(grants),
        }
    }

    fn granted(used: Used) -> BTreeSet<Grant> {
        match used.permissions {
            Permissions::Grants { copy, grants } => {
                assert_eq!(copy, Count::ONE);
                grants
            }
            other @ (Permissions::Questions(_) | Permissions::Nobodys) => panic!("{other:?}"),
        }
    }

    #[test]
    fn each_path_names_the_first_grant_that_covers_it_and_no_other() {
        let held = held(
            false,
            [
                grant(None, ""),
                grant(None, "src"),
                grant(Some("crew"), "src"),
                grant(Some("crew"), "docs"),
            ],
        );
        let paths = [&b"src/a"[..], b"src/b"];
        let used = held.writing(principal(), paths).unwrap();
        assert_eq!(
            used.paths,
            BTreeSet::from(paths.map(|path| Text::new(path.to_vec())))
        );
        // A team's grant comes before a principal's (ADR 0121).
        assert_eq!(granted(used), BTreeSet::from([grant(Some("crew"), "src")]));
        let used = held
            .writing(principal(), [&b"docs/a"[..], b"other"])
            .unwrap();
        assert_eq!(
            granted(used),
            BTreeSet::from([grant(Some("crew"), "docs"), grant(None, "")])
        );
    }

    #[test]
    fn a_grant_covers_whole_components_and_what_none_covers_is_named() {
        let held = held(false, [grant(None, "src")]);
        assert!(held.writing(principal(), [&b"src"[..], b"src/a"]).is_ok());
        assert_eq!(
            held.writing(principal(), [&b"src/a"[..], b"srcx/a", b"sr"]),
            Err(BTreeSet::from([Text::from("srcx/a"), Text::from("sr")]))
        );
    }

    #[test]
    fn an_administrators_role_is_named_alone() {
        let held = held(true, [grant(None, "src")]);
        let used = held
            .writing(principal(), [&b"src/a"[..], b"other"])
            .unwrap();
        assert_eq!(granted(used), BTreeSet::from([Grant::admin(principal())]));
    }

    #[test]
    fn a_request_is_told_apart_by_everything_it_names() {
        let work = |repository, draft: Option<(&str, u64, u64)>| Work {
            undoes: None,
            repository: Count::new(repository).unwrap(),
            draft: draft.map(|(name, instance, version)| Draft {
                name: Text::from(name),
                instance: Count::new(instance).unwrap(),
                version: Count::new(version).unwrap(),
            }),
        };
        let undoing = |position| Work {
            undoes: Some(RefPosition {
                reference: Text::from(MAIN),
                position: Count::new(position).unwrap(),
            }),
            ..work(1, None)
        };
        let one = work(1, Some(("a", 1, 1)));
        let later = work(1, Some(("a", 1, 2)));
        assert!(one.is_same_landing(&later));
        let others = [
            work(2, Some(("a", 1, 1))),
            work(1, Some(("b", 1, 1))),
            work(1, Some(("a", 2, 1))),
            work(1, None),
            undoing(1),
            undoing(2),
        ];
        assert!(!undoing(1).is_same_landing(&undoing(2)));
        let mut requests = BTreeSet::from([one.request(), later.request()]);
        for other in &others {
            assert!(!one.is_same_landing(other), "{other:?}");
            requests.insert(other.request());
        }
        assert_eq!(requests.len(), 8);
    }
}

//! Proposal refs: the names `proposal/<name>` under which a change is put forward for review
//! without landing it (ADR 0105). The review itself is kept outside codehub.

use std::fmt;
use std::str::FromStr;

use crate::domain::source::release::{RefNameError, check_git_ref_format, check_ref_name};

/// The `<name>` of `proposal/<name>`: the form of a
/// [`ReleaseName`](crate::domain::source::release::ReleaseName). A proposal created now must also
/// pass [`ProposalName::check_new`]; one stored before that rule is still read.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ProposalName(String);

impl ProposalName {
    /// The name as text, without `proposal/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Checks the name as one a proposal may be created under: Git must accept it as a tag.
    ///
    /// # Errors
    ///
    /// [`RefNameError::NotGitRef`] where Git would refuse it.
    pub fn check_new(&self) -> Result<(), RefNameError> {
        check_git_ref_format(&self.0)
    }
}

impl FromStr for ProposalName {
    type Err = RefNameError;

    fn from_str(text: &str) -> Result<Self, RefNameError> {
        check_ref_name(text)?;
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Display for ProposalName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proposal_name_takes_the_form_of_a_release_name() {
        assert_eq!(
            "fix/login-1.2"
                .parse::<ProposalName>()
                .map(|n| n.to_string()),
            Ok("fix/login-1.2".to_owned())
        );
        assert_eq!(
            "fix//login".parse::<ProposalName>(),
            Err(RefNameError::EmptySegment)
        );
        assert_eq!(
            "fix login".parse::<ProposalName>(),
            Err(RefNameError::InvalidByte(b' '))
        );
    }

    #[test]
    fn a_new_proposal_takes_the_git_rule_of_a_new_release() {
        for text in ["v1..2", "a.lock", ".x", "v1."] {
            let name: ProposalName = text.parse().unwrap();
            assert_eq!(name.check_new(), Err(RefNameError::NotGitRef), "{text}");
        }
        let control: ProposalName = "fix/login-1.2".parse().unwrap();
        assert_eq!(control.check_new(), Ok(()));
    }

    #[test]
    fn a_proposal_name_reads_back_as_written() {
        let name: ProposalName = "fix/login".parse().unwrap();

        assert_eq!(name.as_str(), "fix/login");
    }
}

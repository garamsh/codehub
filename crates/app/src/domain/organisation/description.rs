//! A repository's description: a line of text the outside sets and the screens show.

use std::fmt;
use std::str::FromStr;

/// The longest description, in characters.
pub const MAX_CHARACTERS: usize = 350;

/// Why text is not a description.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DescriptionError {
    /// The text is longer than 350 characters; carries its length in characters.
    Length(usize),
    /// The text holds a line break or another control character; carries it.
    Control(char),
}

impl fmt::Display for DescriptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(length) => write!(
                f,
                "a description is at most {MAX_CHARACTERS} characters, not {length}"
            ),
            Self::Control(character) => write!(
                f,
                "a description is one line with no control character, not U+{:04X}",
                u32::from(*character)
            ),
        }
    }
}

impl std::error::Error for DescriptionError {}

/// A repository's description: at most 350 characters on one line, with no control character.
/// The empty description is a repository's until one is set.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Description(String);

impl Description {
    /// The description as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `character` ends a line or controls the terminal: the C0 and C1 controls and DEL, which
/// hold `\n` and `\r`, and the line and paragraph separators.
fn breaks_the_line(character: char) -> bool {
    character.is_control() || matches!(character, '\u{2028}' | '\u{2029}')
}

impl FromStr for Description {
    type Err = DescriptionError;

    fn from_str(text: &str) -> Result<Self, DescriptionError> {
        let length = text.chars().count();
        if length > MAX_CHARACTERS {
            return Err(DescriptionError::Length(length));
        }
        if let Some(character) = text.chars().find(|character| breaks_the_line(*character)) {
            return Err(DescriptionError::Control(character));
        }
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Display for Description {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_350_characters_of_any_width_and_refuses_351() {
        let wide = "가".repeat(MAX_CHARACTERS);
        assert_eq!(wide.parse::<Description>().unwrap().as_str(), wide);
        let longer = format!("{wide}a");
        assert_eq!(
            longer.parse::<Description>(),
            Err(DescriptionError::Length(351))
        );
    }

    #[test]
    fn refuses_line_breaks_and_control_characters_and_takes_plain_text() {
        for character in [
            '\n', '\r', '\t', '\u{0}', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}',
        ] {
            let text = format!("one{character}two");
            assert_eq!(
                text.parse::<Description>(),
                Err(DescriptionError::Control(character)),
                "{text:?}"
            );
        }
        assert_eq!(
            "Builds the site — and its docs."
                .parse::<Description>()
                .unwrap()
                .to_string(),
            "Builds the site — and its docs."
        );
    }

    #[test]
    fn the_empty_description_is_the_default() {
        assert_eq!("".parse::<Description>().unwrap(), Description::default());
    }
}

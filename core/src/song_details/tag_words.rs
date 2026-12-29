//! What the words of any tag mean: several names in one text, number codes, the year in a date. The same rules as in the phone apps
//! (`TagWords`), tested with the same cases.

use super::genre_codes;
use icu_normalizer::ComposingNormalizerBorrowed;
use std::collections::HashSet;

/// What formats put between several names, and what people do. A slash or a comma belongs to a name: "R&B/Soul", "Bach, J.S.".
const BETWEEN: [char; 2] = ['\0', ';'];
const UNKNOWN: &str = "<unknown>";
const YEAR_DIGITS: usize = 4;
/// A date with nothing between its parts, such as 19640501.
const DATE_DIGITS: usize = 8;

pub(super) fn genres(said: &[String]) -> Vec<String> {
    once(parted(said).flat_map(genre_codes::genres_in))
}

pub(super) fn composers(said: &[String]) -> Vec<String> {
    once(parted(said).map(str::to_string))
}

/// The first year in a text; 0 when there is none.
pub(super) fn year(said: &str) -> u32 {
    said.split(|c: char| !c.is_ascii_digit())
        .filter(|digits| [YEAR_DIGITS, DATE_DIGITS].contains(&digits.len()))
        .map(|digits| &digits[..YEAR_DIGITS])
        .find(|year| year.starts_with(['1', '2']))
        .and_then(|year| year.parse().ok())
        .unwrap_or(0)
}

/// Two names are one when these are the same: capitals, spaces around them and how a letter is put together do not count.
pub(super) fn fold(name: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(name.trim())
        .to_lowercase()
}

fn parted(said: &[String]) -> impl Iterator<Item = &str> {
    said.iter()
        .flat_map(|text| text.split(BETWEEN))
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != UNKNOWN)
}

fn once(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut had = HashSet::new();
    names.filter(|name| had.insert(fold(name))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    /// The phone apps' own cases: a copy of `app/src/test/resources/library/tags.json` in their repository.
    const CASES: &str = include_str!("../../tests/cases/tags.json");

    #[derive(Deserialize)]
    struct Cases {
        codes: Vec<String>,
        genres: Vec<(Vec<String>, Vec<String>)>,
        composers: Vec<(Vec<String>, Vec<String>)>,
        years: Vec<(String, u32)>,
        same: Vec<(String, String, bool)>,
    }

    #[test]
    fn tags_mean_the_same_as_on_the_phones() {
        let cases: Cases = serde_json::from_str(CASES).expect("the cases");
        assert_eq!(cases.codes, genre_codes::ALL);
        for (said, expected) in &cases.genres {
            assert_eq!(&genres(said), expected, "genres in {said:?}");
        }
        for (said, expected) in &cases.composers {
            assert_eq!(&composers(said), expected, "composers in {said:?}");
        }
        for (said, expected) in &cases.years {
            assert_eq!(year(said), *expected, "the year in {said:?}");
        }
        for (one, other, same) in &cases.same {
            assert_eq!(fold(one) == fold(other), *same, "{one:?} and {other:?}");
        }
    }
}

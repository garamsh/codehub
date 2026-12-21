//! A job's `strategy.matrix` of literal values, expanded as GitHub Actions expands it (ADR 0104).

use serde_norway::{Mapping, Value};

/// One combination of matrix values: each key with its value, in the order the matrix gives them.
pub(crate) type Combination = Vec<(String, String)>;

/// A literal value as text, or `None` for a list, a map, null or an expression.
pub(crate) fn scalar(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Null | Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => return None,
    };
    (!text.contains("${{")).then_some(text)
}

/// The key and literal values of each `(key, value)` of `mapping`, or the reason one is not literal.
fn literal_pairs(mapping: &Mapping) -> Result<Combination, String> {
    mapping
        .iter()
        .map(|(key, value)| {
            let key = scalar(key).ok_or_else(|| "a matrix key that is not text".to_owned())?;
            let value = scalar(value)
                .ok_or_else(|| format!("the matrix value of `{key}` is not a plain value"))?;
            Ok((key, value))
        })
        .collect()
}

/// Whether `combination` gives every pair of `entry` whose key is in `keys` the same value.
fn agrees(combination: &Combination, entry: &Combination, keys: &[String]) -> bool {
    entry
        .iter()
        .filter(|(key, _)| keys.contains(key))
        .all(|(key, value)| {
            combination
                .iter()
                .find(|(held, _)| held == key)
                .is_none_or(|(_, held)| held == value)
        })
}

/// The combinations of the matrix `value`, in order, or the reason it is not one of literal
/// values. `include` adds to each combination it agrees with on the matrix's own keys, and is a
/// combination of its own where it agrees with none; `exclude` removes each it matches.
pub(crate) fn expand(value: &Value) -> Result<Vec<Combination>, String> {
    let Value::Mapping(matrix) = value else {
        return Err("a matrix that is not a map of plain values".to_owned());
    };
    let mut keys = Vec::new();
    let mut combinations: Vec<Combination> = vec![Vec::new()];
    let mut include = Vec::new();
    let mut exclude = Vec::new();
    for (key, values) in matrix {
        let key = scalar(key).ok_or_else(|| "a matrix key that is not text".to_owned())?;
        let Value::Sequence(values) = values else {
            return Err(format!(
                "the matrix's `{key}` is not a list of plain values"
            ));
        };
        if key == "include" || key == "exclude" {
            let entries = values
                .iter()
                .map(|entry| {
                    entry.as_mapping().map_or_else(
                        || Err(format!("an entry of the matrix's `{key}` is not a map")),
                        literal_pairs,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            if key == "include" {
                include = entries;
            } else {
                exclude = entries;
            }
            continue;
        }
        let values = values
            .iter()
            .map(|value| {
                scalar(value)
                    .ok_or_else(|| format!("the matrix value of `{key}` is not a plain value"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        combinations = combinations
            .iter()
            .flat_map(|combination| {
                values.iter().map(|value| {
                    let mut next = combination.clone();
                    next.push((key.clone(), value.clone()));
                    next
                })
            })
            .collect();
        keys.push(key);
    }
    if keys.is_empty() {
        combinations.clear();
    }
    combinations.retain(|combination| {
        !exclude
            .iter()
            .any(|entry| entry.iter().all(|pair| combination.contains(pair)))
    });
    let original = combinations.len();
    for entry in include {
        let mut added = false;
        for combination in combinations.iter_mut().take(original) {
            if agrees(combination, &entry, &keys) {
                for (key, value) in &entry {
                    if keys.contains(key) {
                        continue;
                    }
                    match combination.iter_mut().find(|(held, _)| held == key) {
                        Some(pair) => pair.1.clone_from(value),
                        None => combination.push((key.clone(), value.clone())),
                    }
                }
                added = true;
            }
        }
        if !added {
            combinations.push(entry);
        }
    }
    Ok(combinations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(yaml: &str) -> Result<Vec<Vec<(String, String)>>, String> {
        expand(&serde_norway::from_str(yaml).unwrap())
    }

    fn pairs(items: &[&[(&str, &str)]]) -> Vec<Vec<(String, String)>> {
        items
            .iter()
            .map(|combination| {
                combination
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn crosses_the_keys_in_order() {
        assert_eq!(
            expanded("os: [linux, mac]\nrust: [1, 2]\n").unwrap(),
            pairs(&[
                &[("os", "linux"), ("rust", "1")],
                &[("os", "linux"), ("rust", "2")],
                &[("os", "mac"), ("rust", "1")],
                &[("os", "mac"), ("rust", "2")],
            ])
        );
    }

    #[test]
    fn exclude_removes_each_combination_it_matches() {
        assert_eq!(
            expanded("os: [linux, mac]\nrust: [1, 2]\nexclude:\n  - os: mac\n    rust: 1\n")
                .unwrap(),
            pairs(&[
                &[("os", "linux"), ("rust", "1")],
                &[("os", "linux"), ("rust", "2")],
                &[("os", "mac"), ("rust", "2")],
            ])
        );
    }

    #[test]
    fn include_extends_the_combinations_it_agrees_with_and_adds_the_rest() {
        assert_eq!(
            expanded("os: [linux, mac]\ninclude:\n  - os: linux\n    flag: x\n  - os: windows\n")
                .unwrap(),
            pairs(&[
                &[("os", "linux"), ("flag", "x")],
                &[("os", "mac")],
                &[("os", "windows")],
            ])
        );
    }

    #[test]
    fn a_matrix_of_include_only_has_one_combination_per_entry() {
        assert_eq!(
            expanded("include:\n  - a: 1\n  - a: 2\n").unwrap(),
            pairs(&[&[("a", "1")], &[("a", "2")]])
        );
    }

    #[test]
    fn an_expression_or_a_map_is_not_a_plain_value() {
        assert!(expanded("os: ${{ fromJSON(inputs.os) }}\n").is_err());
        assert!(expanded("os: ['${{ inputs.os }}']\n").is_err());
        assert!(expanded("os: [{name: linux}]\n").is_err());
        assert!(expanded("'${{ inputs.m }}'").is_err());
    }
}

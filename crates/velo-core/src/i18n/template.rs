//! Texts with numbered places for values.

use std::fmt::{Display, Write};

/// Puts `args[n]` in place of each `{n}`. Braces that hold anything else are left as they are.
pub(super) fn fill(template: &str, arguments: &[&dyn Display]) -> String {
    let mut output = String::with_capacity(template.len());
    let mut remainder = template;
    while let Some(open) = remainder.find('{') {
        let (earlier, from_open) = remainder.split_at(open);
        output.push_str(earlier);
        remainder = match argument(from_open, arguments) {
            Some((value, later)) => {
                let _ = write!(output, "{value}");
                later
            }
            None => {
                output.push('{');
                &from_open[1..]
            }
        };
    }
    output + remainder
}

/// The value for the place that `text` starts with, and the text after it.
fn argument<'a, 'v>(
    contents: &'a str,
    arguments: &[&'v dyn Display],
) -> Option<(&'v dyn Display, &'a str)> {
    let (index, later) = contents.strip_prefix('{')?.split_once('}')?;
    let value = arguments.get(index.parse::<usize>().ok()?)?;
    Some((*value, later))
}

#[cfg(test)]
mod tests {
    use super::fill;

    #[test]
    fn numbered_places_are_filled_and_other_braces_kept() {
        assert_eq!(
            fill("{1} of {0} ({0} again)", &[&"two", &1]),
            "1 of two (two again)"
        );
        let untouched = "missing {2}, named {name}, trailing {";
        assert_eq!(fill(untouched, &[&"a"]), untouched);
        assert_eq!(fill("{ {0}", &[&"a"]), "{ a");
    }
}

//! How many columns a text takes in a fixed-width font.

/// The blocks whose characters are two columns wide: CJK, Hangul and full-width forms.
const WIDE: [(char, char); 9] = [
    ('\u{1100}', '\u{115F}'),
    ('\u{2E80}', '\u{303E}'),
    ('\u{3040}', '\u{A4CF}'),
    ('\u{AC00}', '\u{D7A3}'),
    ('\u{F900}', '\u{FAFF}'),
    ('\u{FE10}', '\u{FE6F}'),
    ('\u{FF00}', '\u{FF60}'),
    ('\u{FFE0}', '\u{FFE6}'),
    ('\u{20000}', '\u{2FFFD}'),
];

pub fn char_width(c: char) -> usize {
    // Most text is Latin, below all of them.
    let wide = c >= WIDE[0].0
        && WIDE
            .iter()
            .any(|&(first, latest)| (first..=latest).contains(&c));
    1 + usize::from(wide)
}

pub fn display_width(contents: &str) -> usize {
    contents
        .chars()
        .fold(0, |columns, c| columns + char_width(c))
}

#[cfg(test)]
mod tests {
    use super::display_width;

    #[test]
    fn cjk_takes_two_columns_and_latin_one() {
        for (contents, columns) in [
            ("Settings", 8),
            ("Français / Türkçe / Łódź", 24),
            ("设置 Settings", 13),
            ("繁體中文", 8),
        ] {
            assert_eq!(display_width(contents), columns, "{contents}");
        }
    }
}

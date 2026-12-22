//! The settings file: an ini of `key = value` lines under `[section]`
//! headers, with `;` or `#` comments. Kept as its lines, so that a value
//! changed from the menu replaces its one line and every comment stays.

use velo_game::settings::{Page, SETTINGS, Setting, When};

pub(super) struct File {
    lines: Vec<String>,
}

/// One `key = value` line: its number (from 1), the key and the value,
/// trimmed, without an inline comment.
pub(super) struct Entry<'a> {
    pub(super) line: usize,
    pub(super) key: &'a str,
    pub(super) value: &'a str,
}

/// A line's key and value, if it is a `key = value` line.
fn entry(text_line: &str) -> Option<(&str, &str)> {
    let trim_result = text_line.trim();
    if trim_result.is_empty() || trim_result.starts_with([';', '#', '[']) {
        return None;
    }
    let (lookup_key, value) = trim_result.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((lookup_key.trim(), value.trim()))
}

/// A `key = value` line's inline comment, from its `;` or `#` on (what
/// [`entry`] leaves out of the value), trailing spaces left out.
fn inline_comment(text_line: &str) -> Option<&str> {
    let (_, value) = text_line.split_once('=')?;
    let location = value.find([';', '#'])?;
    Some(value[location..].trim_end())
}

/// The section a page's options are in.
pub(super) fn section(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::Untested => "untested",
    }
}

impl File {
    pub(super) fn parse(contents: &str) -> File {
        // A byte order mark (an editor's "UTF-8 with BOM") would otherwise
        // stay on the first line and hide its key, as `controls.ini` skips it.
        File {
            lines: contents
                .trim_start_matches('\u{FEFF}')
                .lines()
                .map(str::to_owned)
                .collect(),
        }
    }

    /// Lines that are not entries, comments, blank or a section header.
    pub(super) fn strays(&self) -> impl Iterator<Item = usize> + '_ {
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(index, text_line)| {
                let trim_result = text_line.trim();
                let plain = trim_result.is_empty()
                    || trim_result.starts_with([';', '#'])
                    || (trim_result.starts_with('[') && trim_result.ends_with(']'));
                (!plain && entry(text_line).is_none()).then_some(index + 1)
            })
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(index, this_line)| {
                entry(this_line).map(|(lookup_key, value)| Entry {
                    line: index + 1,
                    key: lookup_key,
                    value,
                })
            })
    }

    /// `key = value` in place of the key's last line; a key the file does
    /// not have goes at the end of its section, a section it does not have
    /// at the end of the file. The replaced line's inline comment stays
    /// after the new value.
    pub(super) fn set(&mut self, lookup_key: &str, value: &str, page: Page) {
        let text_line = format!("{lookup_key} = {value}");
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|this_line| entry(this_line).is_some_and(|(k, _)| k == lookup_key))
        {
            self.lines[i] = match inline_comment(&self.lines[i]) {
                Some(comment) => format!("{text_line} {comment}"),
                None => text_line,
            };
            return;
        }
        let header = format!("[{}]", section(page));
        match self
            .lines
            .iter()
            .position(|this_line| this_line.trim() == header)
        {
            Some(begin) => {
                // After the section's last entry, or its header.
                let finish = self.lines[begin + 1..]
                    .iter()
                    .position(|this_line| this_line.trim().starts_with('['))
                    .map_or(self.lines.len(), |this_value| begin + 1 + this_value);
                let later = (begin + 1..finish)
                    .rev()
                    .find(|&index| entry(&self.lines[index]).is_some())
                    .unwrap_or(begin);
                self.lines.insert(later + 1, text_line);
            }
            None => {
                self.lines.push(String::new());
                self.lines.push(header);
                self.lines.push(text_line);
            }
        }
    }

    pub(super) fn text(&self) -> String {
        let mut contents = self.lines.join("\n");
        contents.push('\n');
        contents
    }
}

/// The values an option takes, for its comment and for a warning.
pub(super) fn values(setting: &Setting) -> String {
    let numbers: Vec<Option<i64>> = setting
        .choices
        .iter()
        .map(|choice| {
            choice
                .text
                .parse::<i64>()
                .ok()
                .filter(|&item| item as f64 == choice.value)
        })
        .collect();
    let consecutive = numbers.len() > 4
        && numbers.iter().all(Option::is_some)
        && numbers
            .windows(2)
            .all(|pair| pair[1].unwrap() == pair[0].unwrap() + 1);
    if consecutive {
        return format!(
            "default, {} to {}",
            setting.choices[0].text,
            setting.choices[setting.choices.len() - 1].text
        );
    }
    let mut output = String::from("default");
    for choice in setting.choices {
        output.push_str(", ");
        output.push_str(choice.text);
    }
    output
}

/// When a change takes effect, as the file's comments say it (always English).
pub(super) fn when(when: When) -> String {
    match when {
        When::Now => "Takes effect at once.".into(),
        When::Reset => {
            "Takes effect at once: the title makes its renderer's resources again.".into()
        }
        When::Start(reason) => format!("Takes effect at the next start ({reason})."),
    }
}

/// The file as it is written when there is none: every option at its
/// default, which leaves the title's own values.
pub(super) fn default_text() -> String {
    let mut output = String::from(
        "; The compatibility layer's settings for this title: the title's graphics settings, which the
; console build has no menu for, and the layer's own options.
;
; `default` leaves the title's own value (the layer's, for one of the layer's options): with every key at
; default this file changes nothing. The menu over the game (F10) shows the same options and writes
; each change here at once, keeping these comments. An environment variable that sets the same thing
; (each option's comment names it) wins over this file. Unknown keys and values not listed are
; reported in the log and ignored.
",
    );
    for page in [Page::Picture, Page::Untested] {
        output.push('\n');
        match page {
            Page::Picture => output.push_str("; Settings whose effect was read in the title's code.\n"),
            Page::Untested => output.push_str(
                "; Untested: settings the title reads whose effect on this host is not known. Quality levels:\n\
                 ; low, medium, high, ultra.\n",
            ),
        }
        output.push_str(&format!("[{}]\n", section(page)));
        for setting in SETTINGS.iter().filter(|setting| setting.page == page) {
            output.push('\n');
            output.push_str(&format!("; {}. {}\n", setting.label, setting.about));
            let mut tail = format!("Values: {}. {}", values(setting), when(setting.when));
            if let Some(variable) = setting.env {
                tail.push_str(&format!(" {variable} wins over it."));
            }
            output.push_str(&format!("; {tail}\n"));
            output.push_str(&format!("{} = default\n", setting.key));
        }
    }
    // The layer's own keys (`super::LAYER_KEYS`), not in the menu.
    output.push_str(
        "\n; Layer settings read at startup.\n\
         [layer]\n\
         \n\
         ; Pipeline cache folder. Where compiled pipelines (the driver's blobs) and the lists of the title's\n\
         ; pipelines are kept, in place of the `pipelines` folder of the cache. A path with `;` or `#` in it\n\
         ; cannot be written here (the variable takes any).\n\
         ; Values: default, a folder's path. Takes effect at the next start. VELO_PIPELINE_CACHE_DIR wins over it.\n\
         pipeline_cache_dir = default\n\
         \n\
         ; Keep warmed graphics pipelines resident in system RAM. Enable only on PCs with 64 GB\n\
         ; or more of installed system RAM and sufficient commit headroom.\n\
         ; Values: default (off), off, on. Takes effect at the next start. VELO_KEEP_GRAPHICS_PIPELINES wins.\n\
         keep_graphics_pipelines = default\n",
    );
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_order_mark_does_not_hide_the_first_line() {
        // Notepad's "UTF-8 with BOM" and PowerShell 5's `-Encoding UTF8`
        // start the file with U+FEFF.
        let file = File::parse("\u{FEFF}upscaler = fsr ; comment\n[picture]\nreflex = on\n");
        let entries: Vec<(&str, &str)> =
            file.entries().map(|item| (item.key, item.value)).collect();
        assert_eq!(entries, [("upscaler", "fsr"), ("reflex", "on")]);
        assert_eq!(file.strays().count(), 0);

        let commented = File::parse("\u{FEFF}; The settings\n[picture]\n");
        assert_eq!(commented.strays().count(), 0);
    }

    #[test]
    fn a_value_changed_from_the_menu_keeps_its_lines_comment() {
        let mut file = File::parse(
            "[picture]\nupscaler = fsr ; best on my card\nreflex = on # boost stutters\nsharpening = 0.5\n",
        );
        file.set("upscaler", "dlss", Page::Picture);
        file.set("reflex", "off", Page::Picture);
        file.set("sharpening", "0.2", Page::Picture);
        assert_eq!(
            file.text(),
            "[picture]\nupscaler = dlss ; best on my card\nreflex = off # boost stutters\nsharpening = 0.2\n"
        );
        let entries: Vec<(&str, &str)> =
            file.entries().map(|item| (item.key, item.value)).collect();
        assert_eq!(
            entries,
            [
                ("upscaler", "dlss"),
                ("reflex", "off"),
                ("sharpening", "0.2")
            ]
        );
    }
}

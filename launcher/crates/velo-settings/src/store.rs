use crate::*;
use std::iter;
use std::ops::Range;
#[derive(Clone, Copy, Debug)]
enum Encoding {
    Utf8,
    Bom,
    Little,
    Big,
}
#[derive(Clone, Debug)]
pub struct Ini {
    encoding: Encoding,
    text: String,
}
#[derive(Debug)]
struct Entry {
    section: String,
    key: String,
    line: usize,
    value: Range<usize>,
}
fn uncomment(contents: &str) -> &str {
    for (i, c) in contents.char_indices() {
        if matches!(c, ';' | '#') && contents[..i].ends_with(char::is_whitespace) {
            return &contents[..i];
        }
    }
    contents
}
impl Ini {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn all_values(&self) -> Map<String> {
        self.entries()
            .into_iter()
            .map(|item| (item.key, self.text[item.value].to_string()))
            .collect()
    }
    pub fn decode(raw_bytes: &[u8]) -> Result<Self> {
        let (encoding, contents) = match raw_bytes {
            [0xff, 0xfe, ..] | [0xfe, 0xff, ..] => {
                ensure!(raw_bytes.len().is_multiple_of(2));
                let le = raw_bytes[0] == 255;
                let data_words: Vec<_> = raw_bytes[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|item| {
                        if le {
                            u16::from_le_bytes([item[0], item[1]])
                        } else {
                            u16::from_be_bytes([item[0], item[1]])
                        }
                    })
                    .collect();
                (
                    if le { Encoding::Little } else { Encoding::Big },
                    String::from_utf16(&data_words)?,
                )
            }
            [0xef, 0xbb, 0xbf, tail @ ..] => (Encoding::Bom, std::str::from_utf8(tail)?.into()),
            _ => (Encoding::Utf8, std::str::from_utf8(raw_bytes)?.into()),
        };
        ensure!(!contents.contains('\0'));
        Ok(Self {
            encoding,
            text: contents,
        })
    }
    pub fn encode(&self) -> Vec<u8> {
        match self.encoding {
            Encoding::Utf8 => self.text.as_bytes().to_vec(),
            Encoding::Bom => [b"\xef\xbb\xbf".as_slice(), self.text.as_bytes()].concat(),
            Encoding::Little | Encoding::Big => iter::once(0xfeff)
                .chain(self.text.encode_utf16())
                .flat_map(|item| {
                    if matches!(self.encoding, Encoding::Little) {
                        item.to_le_bytes()
                    } else {
                        item.to_be_bytes()
                    }
                })
                .collect(),
        }
    }
    fn entries(&self) -> Vec<Entry> {
        let mut position = 0;
        let mut section = String::new();
        let mut output = vec![];
        for text_line in self.text.split_inclusive(['\n', '\r']) {
            let begin = position;
            position += text_line.len();
            let trimmed = text_line.trim_start();
            if trimmed.starts_with([';', '#']) {
                continue;
            }
            if let Some(s) = trimmed
                .strip_prefix('[')
                .and_then(|this_value| this_value.split_once(']'))
            {
                section = s.0.trim().to_ascii_lowercase();
                continue;
            }
            if let Some((k, v)) = text_line.split_once('=') {
                let value = v.trim_start_matches([' ', '\t']);
                let origin = position - value.len();
                let value = uncomment(v).trim();
                output.push(Entry {
                    section: section.clone(),
                    key: k.trim().to_ascii_lowercase(),
                    line: begin,
                    value: origin..origin + value.len(),
                })
            }
        }
        output
    }
    pub fn values(&self, section: &str) -> Map<String> {
        self.entries()
            .into_iter()
            .filter(|item| item.section.eq_ignore_ascii_case(section))
            .map(|item| (item.key, self.text[item.value].to_string()))
            .collect()
    }
    /// Comment out every occurrence, so deleting the winning value never revives an older one.
    pub fn archive(&mut self, section: &str, lookup_key: &str) {
        for item in self.entries().into_iter().rev() {
            if item.section.eq_ignore_ascii_case(section)
                && item.key.eq_ignore_ascii_case(lookup_key)
            {
                self.text.insert_str(item.line, "; archived: ")
            }
        }
    }
    /// The game reads the last occurrence across sections. Remove all occurrences
    /// on reset so a shadowed value cannot become active again.
    pub fn set_game(&mut self, lookup_key: &str, value: &str) -> Result<()> {
        let entries = self.entries();
        let mut matching = entries
            .iter()
            .filter(|entry| entry.key.eq_ignore_ascii_case(lookup_key));
        if value != "default" {
            let section = matching
                .next_back()
                .map_or("picture", |this_value| this_value.section.as_str());
            return self.set(section, lookup_key, value);
        }
        for record in matching.rev() {
            let text_line = &self.text[record.line..];
            let finish = text_line.find(['\r', '\n']).unwrap_or(text_line.len());
            let comment = text_line[record.value.end - record.line..finish].trim_start();
            let keep = if comment.starts_with([';', '#']) {
                comment.to_owned()
            } else {
                String::new()
            };
            let mut length = finish;
            if keep.is_empty() {
                length += if text_line[finish..].starts_with("\r\n") {
                    2
                } else {
                    usize::from(finish < text_line.len())
                };
            }
            self.text
                .replace_range(record.line..record.line + length, &keep);
        }
        Ok(())
    }
    pub fn migrate(&mut self) {
        for item in self.entries().into_iter().rev() {
            if dormant(&item.key.to_ascii_uppercase(), true) {
                self.text.insert_str(item.line, "; archived: ")
            }
        }
    }
    pub fn set(&mut self, section: &str, lookup_key: &str, value: &str) -> Result<()> {
        ensure!(
            !section.contains(['[', ']', '\n', '\r', '\0'])
                && !lookup_key.is_empty()
                && !lookup_key.contains(['=', '\r', '\n', ';', '#', '[', '\0'])
                && !value.contains(['\r', '\n', '\0'])
                && uncomment(value) == value
                && !value.starts_with([';', '#'])
                && value == value.trim()
                && !dormant(&lookup_key.to_ascii_uppercase(), false)
        );
        if let Some(e) = self.entries().into_iter().rev().find(|item| {
            item.key.eq_ignore_ascii_case(lookup_key) && item.section.eq_ignore_ascii_case(section)
        }) {
            self.text.replace_range(e.value, value)
        } else {
            let nl = if self.text.contains("\r\n") {
                "\r\n"
            } else if self.text.contains('\r') {
                "\r"
            } else {
                "\n"
            };
            let mut begin = 0;
            let mut none = None;
            let mut active = section.is_empty();
            for text_line in self.text.split_inclusive(['\n', '\r']) {
                if let Some((name, _)) = text_line
                    .trim_start()
                    .strip_prefix('[')
                    .and_then(|this_value| this_value.split_once(']'))
                {
                    if active {
                        none = Some(begin)
                    }
                    active = name.trim().eq_ignore_ascii_case(section)
                }
                begin += text_line.len()
            }
            if active {
                none = Some(begin)
            }
            let position = none.unwrap_or(begin);
            let prefix = if position != 0 && !self.text[..position].ends_with(['\n', '\r']) {
                nl
            } else {
                ""
            };
            let header = if none.is_none() {
                format!("[{section}]{nl}")
            } else {
                String::new()
            };
            self.text.insert_str(
                position,
                &format!("{prefix}{header}{lookup_key} = {value}{nl}"),
            )
        }
        ensure!(
            self.values(section)
                .get(&lookup_key.to_ascii_lowercase())
                .is_some_and(|this_value| this_value == value)
        );
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_encodings() {
        for encoding in [
            Encoding::Little,
            Encoding::Big,
            Encoding::Utf8,
            Encoding::Bom,
        ] {
            let initial = Ini {
                encoding,
                text: "; 海\r\n[Display]\r\nUnknown!\r\nA = old\r\na  =  1  ; comment\r\nb=x"
                    .into(),
            };
            let mut decode_result = Ini::decode(&initial.encode()).unwrap();
            assert_eq!(decode_result.encode(), initial.encode());
            decode_result.set("display", "a", "2").unwrap();
            assert_eq!(decode_result.text, initial.text.replace("1  ;", "2  ;"));
            decode_result.archive("display", "a");
            assert!(!decode_result.values("display").contains_key("a"));
        }
    }
    #[test]
    fn migration_idempotent() {
        let mut decode_result=Ini::decode(b"; comment\nframe_cap=auto\nFrame_Pacing=1\nVELO_DESIRED_FPS=30\nmax_refresh=144\npreserve=1").unwrap();
        decode_result.migrate();
        assert_eq!(decode_result.values("").len(), 1);
        let previous = decode_result.encode();
        decode_result.migrate();
        assert_eq!(decode_result.encode(), previous)
    }
    #[test]
    fn empty_and_invalid() {
        assert!(Ini::decode(&[255, 254, 0]).is_err());
        let mut decode_result = Ini::decode(b"").unwrap();
        decode_result.set("picture", "frame_rate", "60").unwrap();
        decode_result.set("", "vsync", "off").unwrap();
        assert_eq!(decode_result.values("")["vsync"], "off");
        assert!(decode_result.set("", "frame_pacing", "on").is_err())
    }
}

#[test]
fn comment_boundaries() {
    let mut decode_result =
        Ini::decode(b"x=D:\\#mods\\tune.json ; note\ry=a;b\r[z]\rkey=a # x\r").unwrap();
    assert_eq!(decode_result.values("")["x"], r"D:\#mods\tune.json");
    assert_eq!(decode_result.values("")["y"], "a;b");
    decode_result.set("z", "key", "a;b").unwrap();
    decode_result
        .set("z", "path", r"D:\#mods\tune.json")
        .unwrap();
    assert!(
        decode_result
            .text()
            .ends_with("key=a;b # x\rpath = D:\\#mods\\tune.json\r")
    );
}

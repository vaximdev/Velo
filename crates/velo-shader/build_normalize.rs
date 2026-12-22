const PUNCT3: [&str; 4] = ["...", "..=", "<<=", ">>="];
const PUNCT2: [&str; 20] = [
    "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "^=", "&=",
    "|=", "<<", ">>", "..",
];

pub const TRANSLATOR_DOMAIN: &[u8] = b"velo-translator-v1";
pub const SCOPED_DOMAIN: &[u8] = b"velo-scoped-source-v1";
pub const SELF_DOMAIN: &[u8] = b"velo-shader-cache-source-v1";

pub fn tokens(contents: &str) -> Vec<String> {
    let s: Vec<char> = contents.chars().collect();
    let mut output = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c.is_whitespace() || c == '\u{feff}' {
            i += 1;
        } else if c == '/' && s.get(i + 1) == Some(&'/') {
            while i < s.len() && s[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && s.get(i + 1) == Some(&'*') {
            i = block_comment_end(&s, i);
        } else {
            let finish = string_end(&s, i)
                .or_else(|| char_end(&s, i))
                .map(|finish| suffix_end(&s, finish))
                .unwrap_or_else(|| plain_end(&s, i));
            output.push(s[i..finish].iter().collect());
            i = finish;
        }
    }
    output
}

fn block_comment_end(s: &[char], mut number: usize) -> usize {
    let mut depth = 0usize;
    while number < s.len() {
        if s[number] == '/' && s.get(number + 1) == Some(&'*') {
            depth += 1;
            number += 2;
        } else if s[number] == '*' && s.get(number + 1) == Some(&'/') {
            depth -= 1;
            number += 2;
            if depth == 0 {
                return number;
            }
        } else {
            number += 1;
        }
    }
    number
}

fn string_end(s: &[char], number: usize) -> Option<usize> {
    for prefix in ["br", "cr", "r", "b", "c", ""] {
        let p: Vec<char> = prefix.chars().collect();
        if s.get(number..number + p.len()) != Some(&p[..]) {
            continue;
        }
        let mut j = number + p.len();
        if prefix.ends_with('r') {
            let hashes = s[j..].iter().take_while(|&&item| item == '#').count();
            j += hashes;
            if s.get(j) != Some(&'"') {
                continue;
            }
            let mut k = j + 1;
            while k < s.len() {
                if s[k] == '"'
                    && s[k + 1..]
                        .iter()
                        .take(hashes)
                        .filter(|&&item| item == '#')
                        .count()
                        == hashes
                {
                    return Some((k + 1 + hashes).min(s.len()));
                }
                k += 1;
            }
            return Some(s.len());
        }
        if s.get(j) != Some(&'"') {
            continue;
        }
        let mut k = j + 1;
        while k < s.len() {
            match s[k] {
                '\\' => k += 2,
                '"' => return Some(k + 1),
                _ => k += 1,
            }
        }
        return Some(s.len());
    }
    None
}

fn char_end(s: &[char], number: usize) -> Option<usize> {
    let q = if s[number] == 'b' && s.get(number + 1) == Some(&'\'') {
        number + 1
    } else {
        number
    };
    if s[q] != '\'' {
        return None;
    }
    if s.get(q + 1) == Some(&'\\') {
        let mut k = q + 3;
        while k < s.len() && s[k] != '\'' {
            k += 1;
        }
        return Some((k + 1).min(s.len()));
    }
    if s.get(q + 2) == Some(&'\'') {
        return Some(q + 3);
    }
    if q != number {
        return None;
    }
    let mut k = q + 1;
    while k < s.len() && ident_continue(s[k]) {
        k += 1;
    }
    Some(k)
}

fn ident_start(c: char) -> bool {
    c == '_' || unicode_ident::is_xid_start(c)
}

fn ident_continue(c: char) -> bool {
    unicode_ident::is_xid_continue(c)
}

fn suffix_end(s: &[char], end: usize) -> usize {
    let closed = matches!(s.get(end.wrapping_sub(1)), Some('"' | '\'' | '#'));
    if !closed || !s.get(end).is_some_and(|&value| ident_start(value)) {
        return end;
    }
    let mut this_end = end;
    while this_end < s.len() && ident_continue(s[this_end]) {
        this_end += 1;
    }
    this_end
}

fn plain_end(s: &[char], number: usize) -> usize {
    let data_word = ident_continue;
    let c = s[number];
    if c == 'r'
        && s.get(number + 1) == Some(&'#')
        && s.get(number + 2).is_some_and(|&value| ident_start(value))
    {
        let mut k = number + 2;
        while k < s.len() && data_word(s[k]) {
            k += 1;
        }
        return k;
    }
    if c.is_ascii_digit() {
        let hex = s
            .get(number + 1)
            .is_some_and(|&value| value == 'x' || value == 'X');
        let mut k = number;
        loop {
            while k < s.len() && data_word(s[k]) {
                k += 1;
            }
            let exponent = !hex
                && matches!(s[k - 1], 'e' | 'E')
                && s.get(k).is_some_and(|&value| value == '+' || value == '-');
            let fraction = s.get(k) == Some(&'.') && s.get(k + 1).is_some_and(char::is_ascii_digit);
            let trailing_dot = !hex
                && s.get(k) == Some(&'.')
                && !s
                    .get(k + 1)
                    .is_some_and(|&value| value == '.' || data_word(value))
                && s[number..k]
                    .iter()
                    .all(|&item| item.is_ascii_digit() || item == '_');
            if exponent || fraction {
                k += 1;
            } else if trailing_dot {
                return k + 1;
            } else {
                return k;
            }
        }
    }
    if ident_start(c) {
        let mut this_number = number;
        while this_number < s.len() && data_word(s[this_number]) {
            this_number += 1;
        }
        return this_number;
    }
    for item in PUNCT3.iter().chain(PUNCT2.iter()) {
        let p: Vec<char> = item.chars().collect();
        if s.get(number..number + p.len()) == Some(&p[..]) {
            return number + p.len();
        }
    }
    number + 1
}

fn attribute_end(texts: &[String], number: usize) -> Option<usize> {
    if texts.get(number).map(String::as_str) != Some("#")
        || texts.get(number + 1).map(String::as_str) != Some("[")
    {
        return None;
    }
    let mut depth = 0usize;
    for (index, tok) in texts.iter().enumerate().skip(number + 1) {
        match tok.as_str() {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_test_attribute(texts: &[String], number: usize) -> Option<usize> {
    let finish = attribute_end(texts, number)?;
    let inner: Vec<&str> = texts[number + 2..finish - 1]
        .iter()
        .map(String::as_str)
        .collect();
    matches!(inner[..], ["cfg", "(", "test", ")"] | ["test"]).then_some(finish)
}

fn item_end(texts: &[String], mut number: usize) -> usize {
    while let Some(finish) = attribute_end(texts, number) {
        number = finish;
    }
    let mut depth = 0usize;
    let mut braced = false;
    while number < texts.len() {
        match texts[number].as_str() {
            "(" | "[" | "{" => {
                if depth == 0 {
                    braced = texts[number] == "{";
                }
                depth += 1;
            }
            ")" | "]" | "}" => {
                if depth == 0 {
                    return number;
                }
                depth -= 1;
                if depth == 0 && braced {
                    return number + 1;
                }
            }
            ";" | "," if depth == 0 => return number + 1,
            _ => {}
        }
        number += 1;
    }
    number
}

fn macro_call_end(t: &[String], number: usize) -> Option<usize> {
    let ident = |tok: Option<&String>| tok.is_some_and(|tok| tok.starts_with(ident_start));
    let open = if t[number] == "macro_rules" && ident(t.get(number + 2)) {
        number + 3
    } else {
        number + 2
    };
    let opened = matches!(t.get(open).map(String::as_str), Some("(" | "[" | "{"));
    if !ident(t.get(number)) || t.get(number + 1).map(String::as_str) != Some("!") || !opened {
        return None;
    }
    let mut depth = 0usize;
    for (index, tok) in t.iter().enumerate().skip(open) {
        match tok.as_str() {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn without_tests(texts: Vec<String>) -> Vec<String> {
    let mut output = Vec::with_capacity(texts.len());
    let mut i = 0;
    while i < texts.len() {
        if let Some(finish) = macro_call_end(&texts, i) {
            output.extend_from_slice(&texts[i..finish]);
            i = finish;
            continue;
        }
        match is_test_attribute(&texts, i) {
            Some(finish) => i = item_end(&texts, finish),
            None => {
                output.push(texts[i].clone());
                i += 1;
            }
        }
    }
    output
}

pub fn code_tokens(contents: &str) -> Vec<String> {
    without_tests(tokens(contents))
}

fn push(output: &mut Vec<u8>, raw_bytes: &[u8]) {
    output.extend((raw_bytes.len() as u64).to_le_bytes());
    output.extend(raw_bytes);
}

fn tracing_call_end(t: &[String], i: usize) -> Option<usize> {
    if t.get(i).map(String::as_str) != Some("tracing")
        || t.get(i + 1).map(String::as_str) != Some("::")
        || !matches!(
            t.get(i + 2).map(String::as_str),
            Some("trace" | "debug" | "info" | "warn" | "error")
        )
        || t.get(i + 3).map(String::as_str) != Some("!")
        || !matches!(t.get(i + 4).map(String::as_str), Some("(" | "[" | "{"))
    {
        return None;
    }
    let mut depth = 0usize;
    for (index, tok) in t.iter().enumerate().skip(i + 4) {
        match tok.as_str() {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let finish = index + 1;
                    return Some(if t.get(finish).map(String::as_str) == Some(";") {
                        finish + 1
                    } else {
                        finish
                    });
                }
            }
            _ => {}
        }
    }
    None
}

pub fn without_tracing(texts: Vec<String>) -> Vec<String> {
    let mut output = Vec::with_capacity(texts.len());
    let mut i = 0;
    while i < texts.len() {
        if let Some(finish) = tracing_call_end(&texts, i) {
            i = finish;
        } else {
            output.push(texts[i].clone());
            i += 1;
        }
    }
    output
}

fn encode_tokens(tokens: Vec<String>) -> Vec<u8> {
    let mut output = Vec::new();
    for tok in tokens {
        push(&mut output, tok.as_bytes());
    }
    output
}

pub fn normalized(contents: &str) -> Vec<u8> {
    encode_tokens(code_tokens(contents))
}

pub fn normalized_without_tracing(contents: &str) -> Vec<u8> {
    encode_tokens(without_tracing(code_tokens(contents)))
}

pub fn digest_input<'a>(
    domain: &[u8],
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<u8> {
    let mut output = Vec::new();
    push(&mut output, domain);
    for (file_path, contents) in files {
        push(&mut output, file_path.as_bytes());
        push(&mut output, &normalized(contents));
    }
    output
}

pub fn digest_input_without_tracing<'a>(
    domain: &[u8],
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<u8> {
    let mut output = Vec::new();
    push(&mut output, domain);
    for (file_path, contents) in files {
        push(&mut output, file_path.as_bytes());
        push(&mut output, &normalized_without_tracing(contents));
    }
    output
}

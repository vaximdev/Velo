//! The JSON that a locale file is made of: strings, arrays and objects. Written here so that the
//! crate under all others needs nothing to build.

use std::iter::Peekable;
use std::result;
use std::str::CharIndices;

type Result<T> = result::Result<T, String>;

pub enum Value {
    Text(String),
    List(Vec<Value>),
    /// In the order of the file, repeated names included.
    Table(Vec<(String, Value)>),
}

impl Value {
    pub fn text(self) -> Result<String> {
        match self {
            Self::Text(contents) => Ok(contents),
            _ => Err("expected a string".into()),
        }
    }

    pub fn list(self) -> Result<Vec<Self>> {
        match self {
            Self::List(items) => Ok(items),
            _ => Err("expected an array".into()),
        }
    }

    pub fn table(self) -> Result<Vec<(String, Self)>> {
        match self {
            Self::Table(fields) => Ok(fields),
            _ => Err("expected an object".into()),
        }
    }
}

/// Parses a whole file. A byte order mark at its start is skipped.
pub fn parse(contents: &str) -> Result<Value> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut source = Source {
        chars: contents.char_indices().peekable(),
        len: contents.len(),
    };
    let value = source.value()?;
    match source.token() {
        None => Ok(value),
        Some(_) => Err(source.unexpected("the end")),
    }
}

struct Source<'a> {
    chars: Peekable<CharIndices<'a>>,
    len: usize,
}

impl Source<'_> {
    /// The next character that is not blank, without taking it.
    fn token(&mut self) -> Option<char> {
        while self
            .chars
            .next_if(|(_, c)| matches!(c, ' ' | '\t' | '\r' | '\n'))
            .is_some()
        {}
        self.chars.peek().map(|&(_, item)| item)
    }

    /// Takes the next token if it is `wanted`.
    fn take(&mut self, desired: char) -> bool {
        let located = self.token() == Some(desired);
        if located {
            self.chars.next();
        }
        located
    }

    fn need(&mut self, desired: char) -> Result<()> {
        if self.take(desired) {
            Ok(())
        } else {
            Err(self.unexpected(&format!("{desired:?}")))
        }
    }

    fn unexpected(&mut self, desired: &str) -> String {
        match self.chars.peek() {
            Some((location, located)) => {
                format!("expected {desired} at byte {location}, got {located:?}")
            }
            None => format!("expected {desired} at byte {}, got the end", self.len),
        }
    }

    fn value(&mut self) -> Result<Value> {
        match self.token() {
            Some('"') => self.string().map(Value::Text),
            Some('[') => self.items('[', ']', Self::value).map(Value::List),
            Some('{') => self
                .items('{', '}', |source| {
                    let name = source.string()?;
                    source.need(':')?;
                    Ok((name, source.value()?))
                })
                .map(Value::Table),
            _ => Err(self.unexpected("a string, array or object")),
        }
    }

    /// What stands between `open` and `close`, separated by commas.
    fn items<T>(
        &mut self,
        open: char,
        close: char,
        mut item: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<Vec<T>> {
        self.need(open)?;
        let mut items = Vec::new();
        if self.take(close) {
            return Ok(items);
        }
        loop {
            items.push(item(self)?);
            if self.take(close) {
                return Ok(items);
            }
            self.need(',')?;
        }
    }

    fn string(&mut self) -> Result<String> {
        self.need('"')?;
        let mut output = String::new();
        loop {
            match self.char()? {
                '"' => return Ok(output),
                '\\' => output.push(self.escape()?),
                c if c < ' ' => return Err(format!("unescaped control character {c:?}")),
                c => output.push(c),
            }
        }
    }

    /// The next character of a string.
    fn char(&mut self) -> Result<char> {
        let (_, c) = self.chars.next().ok_or("unterminated string")?;
        Ok(c)
    }

    fn escape(&mut self) -> Result<char> {
        Ok(match self.char()? {
            c @ ('"' | '\\' | '/') => c,
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => return self.unicode(),
            another => return Err(format!("unsupported escape \\{another}")),
        })
    }

    /// The rest of `\uXXXX`, and of the second half if this is the first of a surrogate pair.
    fn unicode(&mut self) -> Result<char> {
        let first = self.hex4()?;
        let mut units = vec![first];
        if (0xD800..0xDC00).contains(&first) {
            if (self.char()?, self.char()?) != ('\\', 'u') {
                return Err("unpaired high surrogate in \\u escape".into());
            }
            units.push(self.hex4()?);
        }
        match char::decode_utf16(units).next() {
            Some(Ok(c)) => Ok(c),
            _ => Err("invalid surrogate in \\u escape".into()),
        }
    }

    fn hex4(&mut self) -> Result<u16> {
        let mut unit = 0;
        for _ in 0..4 {
            let char_result = self.char()?;
            let digit = char_result
                .to_digit(16)
                .ok_or_else(|| format!("invalid hex digit {char_result:?} in \\u escape"))?;
            unit = unit << 4 | digit as u16;
        }
        Ok(unit)
    }
}

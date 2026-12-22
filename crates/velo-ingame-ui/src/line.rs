use core::fmt;

#[derive(Clone, Copy)]
pub struct Line<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Line<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Removes and returns the last character.
    pub fn pop(&mut self) -> Option<char> {
        let next_back_result = self.as_str().chars().next_back()?;
        self.len -= next_back_result.len_utf8();
        Some(next_back_result)
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn format(arguments: fmt::Arguments) -> Self {
        let mut l = Self::new();
        let _ = fmt::Write::write_fmt(&mut l, arguments);
        l
    }
}

impl<const N: usize> PartialEq for Line<N> {
    fn eq(&self, another: &Self) -> bool {
        self.as_str() == another.as_str()
    }
}

impl<const N: usize> Eq for Line<N> {}

impl<const N: usize> core::hash::Hash for Line<N> {
    fn hash<H: core::hash::Hasher>(&self, current_state: &mut H) {
        self.as_str().hash(current_state);
    }
}

impl<const N: usize> Default for Line<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Write for Line<N> {
    fn write_str(&mut self, contents: &str) -> fmt::Result {
        let space_left = N - self.len;
        let mut take = contents.len().min(space_left);
        while !contents.is_char_boundary(take) {
            take -= 1;
        }
        self.buf[self.len..self.len + take].copy_from_slice(&contents.as_bytes()[..take]);
        self.len += take;
        if take < contents.len() {
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

impl<const N: usize> fmt::Debug for Line<N> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), formatter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_into_a_fixed_buffer() {
        let format_result = Line::<32>::format(format_args!("{:.0} FPS · {:.1} ms", 76.3, 13.14));
        assert_eq!(format_result.as_str(), "76 FPS · 13.1 ms");
    }

    #[test]
    fn overflow_truncates_on_a_char_boundary() {
        let format_result = Line::<6>::format(format_args!("ab··"));
        assert_eq!(format_result.as_str(), "ab··");
        let format_result = Line::<5>::format(format_args!("ab··"));
        assert_eq!(format_result.as_str(), "ab·");
    }
}

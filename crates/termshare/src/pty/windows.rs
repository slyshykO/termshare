use std::path::{Path, PathBuf};

pub fn executable(path: &Path) -> Option<PathBuf> {
    let path = if path.extension().is_none() {
        path.with_extension("exe")
    } else {
        path.to_owned()
    };
    (path.extension()?.eq_ignore_ascii_case("exe") && path.is_file()).then_some(path)
}

/// With inherited cursor state, ConPTY requests the initial position before
/// handing control to the child. Never search subsequent device traffic.
pub struct StartupQuery {
    remaining: &'static [u8],
}

impl Default for StartupQuery {
    fn default() -> Self {
        Self {
            remaining: b"\x1b[6n",
        }
    }
}

impl StartupQuery {
    pub fn consume(&mut self, bytes: &[u8]) -> bool {
        for &byte in bytes {
            if self.remaining.first() != Some(&byte) {
                self.remaining = &[];
                return false;
            }
            self.remaining = &self.remaining[1..];
            if self.remaining.is_empty() {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_answer_a_leading_cursor_query_once() {
        let mut query = StartupQuery::default();
        assert!(!query.consume(b"\x1b["));
        assert!(query.consume(b"6nhello"));
        assert!(!query.consume(b"\x1b[6n"));
        let mut query = StartupQuery::default();
        assert!(!query.consume(b"prompt"));
        assert!(!query.consume(b"\x1b[6n"));
    }
}

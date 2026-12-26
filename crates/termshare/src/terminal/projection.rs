//! Keep one parser across all chunks, with vte's bounded OSC storage.
use vte::{Parser, Perform};

#[derive(Default)]
pub struct Projection {
    parser: Parser,
    text: Text,
}

#[derive(Default)]
struct Text(String);

impl Perform for Text {
    fn print(&mut self, c: char) {
        if !c.is_control() {
            self.0.push(c);
        }
    }

    fn execute(&mut self, byte: u8) {
        if matches!(byte, b'\t' | b'\r' | b'\n') {
            self.0.push(char::from(byte));
        }
    }
}

impl Projection {
    pub fn feed(&mut self, bytes: &[u8]) -> &str {
        self.text.0.clear();
        self.parser.advance(&mut self.text, bytes);
        &self.text.0
    }

    pub fn finish(&mut self) -> &str {
        // NUL completes an invalid trailing UTF-8 prefix without printing itself.
        self.feed(&[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unterminated_osc_does_not_accumulate_in_output_or_grid() {
        use crate::terminal::display::Grid;
        let mut projection = Projection::default();
        let mut grid = Grid::new(80, 24, true);
        let block = [b'a'; 16 * 1024];
        for bytes in std::iter::once(b"before\x1b]52;c;".as_slice())
            .chain(std::iter::repeat_n(block.as_slice(), 256))
            .chain(std::iter::once(b"\x1b\\after".as_slice()))
        {
            assert!(grid.feed(bytes).is_empty());
            assert!(matches!(projection.feed(bytes), "before" | "" | "after"));
        }
        assert_eq!(grid.screen().contents(), "beforeafter");
    }

    #[test]
    fn split_unicode_controls_osc_and_progress() {
        let input = "Готово🦀\x1b[31m你\x1b[0m\x1b]52;c;secret\x1b\\\r10%\r20%\t\n";
        for chunk in 1..=input.len() {
            let mut parser = Projection::default();
            let mut out = String::new();
            for bytes in input.as_bytes().chunks(chunk) {
                out.push_str(parser.feed(bytes));
            }
            assert_eq!(out, "Готово🦀你\r10%\r20%\t\n");
        }
        let mut parser = Projection::default();
        assert_eq!(parser.feed(b"end\xf0\x9f"), "end");
        assert_eq!(parser.finish(), "\u{fffd}");
    }
}

//! Makes text safe to show on a terminal.

use std::path::Path;

/// Whether the character reorders or breaks a line on screen, though it is not a
/// control character.
fn moves_text(c: char) -> bool {
    matches!(
        c,
        '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// The text with its control characters, and those that reorder or break a line,
/// written out, so that nothing that is shown can send codes to the terminal or
/// fake another line.
#[must_use]
pub fn clean(text: &str) -> String {
    let mut clean = String::new();
    for c in text.chars() {
        if c.is_control() || moves_text(c) {
            clean.extend(c.escape_default());
        } else {
            clean.push(c);
        }
    }
    clean
}

/// The path, made as safe to show as [`clean`] makes any text.
#[must_use]
pub fn clean_path(path: &Path) -> String {
    clean(&path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn writes_out_what_would_change_the_screen() {
        assert_eq!(clean("a\\b\tc\nd\u{1b}[2J"), "a\\b\\tc\\nd\\u{1b}[2J");
        // Marks and overrides of direction, and separators of lines.
        for c in [
            '\u{61c}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}', '\u{202a}', '\u{202b}',
            '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            let written = format!("a\\u{{{:x}}}b", u32::from(c));
            assert_eq!(clean(&format!("a{c}b")), written);
        }
        // The joiner of an emoji stays, and so do other letters.
        let kept = "caf\u{e9} \u{1f469}\u{200d}\u{1f4bb} \u{5d0}\u{200c}";
        assert_eq!(clean(kept), kept);
    }
}

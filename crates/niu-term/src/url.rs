//! URL detection in terminal rows (for Ctrl+Click) and a scheme allow-list.

/// Returns the URL covering column `col` in `row` (one `char` per cell), if any.
pub fn url_at(row: &[char], col: usize) -> Option<String> {
    if col >= row.len() || !is_url_char(row[col]) {
        return None;
    }
    let mut start = col;
    while start > 0 && is_url_char(row[start - 1]) {
        start -= 1;
    }
    let mut end = col + 1;
    while end < row.len() && is_url_char(row[end]) {
        end += 1;
    }
    // A candidate token may be glued to leading text, e.g. `(https://x.y` or `see:https://…`.
    let token: String = row[start..end].iter().collect();
    for scheme in ["https://", "http://", "file://"] {
        if let Some(off) = token.find(scheme) {
            let abs_start = start + token[..off].chars().count();
            if col < abs_start {
                return None;
            }
            let mut url: String = token[off..].to_string();
            trim_trailing(&mut url);
            let url_end = abs_start + url.chars().count();
            if col < url_end && url.len() > scheme.len() {
                return Some(url);
            }
            return None;
        }
    }
    None
}

fn is_url_char(c: char) -> bool {
    !c.is_whitespace() && !c.is_control() && !matches!(c, '<' | '>' | '"' | '`' | '\0' | '\u{2502}')
}

fn trim_trailing(s: &mut String) {
    loop {
        let Some(last) = s.chars().last() else { return };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' => s.matches('(').count() < s.matches(')').count(),
            ']' => s.matches('[').count() < s.matches(']').count(),
            '}' => s.matches('{').count() < s.matches('}').count(),
            _ => false,
        };
        if strip {
            s.pop();
        } else {
            return;
        }
    }
}

/// Only http(s) and file URLs may be opened from terminal output.
pub fn is_safe_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["https://", "http://", "file://"].iter().any(|s| lower.starts_with(s))
        && !url.chars().any(|c| c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn finds_plain_url() {
        let r = row("see https://example.com/a?b=1 now");
        assert_eq!(url_at(&r, 6).as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(url_at(&r, 20).as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(url_at(&r, 1), None);
        assert_eq!(url_at(&r, 28).as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(url_at(&r, 29), None);
    }

    #[test]
    fn trims_punctuation_and_unbalanced_parens() {
        let r = row("(https://example.com/x).");
        assert_eq!(url_at(&r, 5).as_deref(), Some("https://example.com/x"));
        let r = row("https://en.wikipedia.org/wiki/Rust_(language),");
        assert_eq!(url_at(&r, 10).as_deref(), Some("https://en.wikipedia.org/wiki/Rust_(language)"));
    }

    #[test]
    fn leading_glue_is_not_part_of_url() {
        let r = row("see:https://a.io/x");
        assert_eq!(url_at(&r, 1), None);
        assert_eq!(url_at(&r, 8).as_deref(), Some("https://a.io/x"));
    }

    #[test]
    fn scheme_allow_list() {
        assert!(is_safe_url("https://a.io"));
        assert!(is_safe_url("HTTP://a.io"));
        assert!(!is_safe_url("javascript:alert(1)"));
        assert!(!is_safe_url("ms-msdt:/id PCWDiagnostic"));
        assert!(!is_safe_url("https://a.io\u{1b}[0m"));
    }
}

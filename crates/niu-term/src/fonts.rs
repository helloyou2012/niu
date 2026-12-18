//! Monospace font selection with fallbacks.
//!
//! A terminal grid needs a *monospace* font: with a proportional one, glyphs cannot be pinned
//! to cells. The configured family is used when it is installed and monospace; otherwise the
//! first usable fallback is chosen and a warning is produced for the UI.

/// Tried in order after the configured family.
pub const FALLBACKS: &[&str] = &[
    "Cascadia Mono",
    "Cascadia Code",
    "Consolas",
    "JetBrains Mono",
    "Fira Code",
    "Lucida Console",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Menlo",
    "Monaco",
    "Courier New",
    "FreeMono",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontChoice {
    pub family: String,
    pub warning: Option<String>,
}

/// `installed`: family names known to the platform. `is_monospace`: probes a family.
pub fn choose(wanted: &str, installed: &[String], is_monospace: &dyn Fn(&str) -> bool) -> FontChoice {
    let find = |name: &str| installed.iter().find(|i| i.eq_ignore_ascii_case(name)).cloned();

    let why_not = match find(wanted) {
        Some(f) if is_monospace(&f) => return FontChoice { family: f, warning: None },
        Some(_) => format!("font `{wanted}` is not monospace"),
        None => format!("font `{wanted}` is not installed"),
    };
    for cand in FALLBACKS {
        if cand.eq_ignore_ascii_case(wanted) {
            continue;
        }
        if let Some(f) = find(cand) {
            if is_monospace(&f) {
                let warning = Some(format!("{why_not}; using `{f}`"));
                return FontChoice { family: f, warning };
            }
        }
    }
    // Nothing verified: keep the user's choice and say so.
    FontChoice {
        family: wanted.to_string(),
        warning: Some(format!("{why_not}; no monospace fallback found, text alignment may be off")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn configured_font_wins_when_usable() {
        let c = choose("Consolas", &installed(&["Arial", "consolas"]), &|f| f == "consolas");
        assert_eq!(c, FontChoice { family: "consolas".into(), warning: None });
    }

    #[test]
    fn missing_font_falls_back_with_warning() {
        let c = choose("Cascadia Mono", &installed(&["Inter", "DejaVu Sans Mono"]), &|f| f.contains("Mono"));
        assert_eq!(c.family, "DejaVu Sans Mono");
        assert!(c.warning.unwrap().contains("not installed"));
    }

    #[test]
    fn proportional_font_is_rejected() {
        let c = choose("Inter", &installed(&["Inter", "Consolas"]), &|f| f == "Consolas");
        assert_eq!(c.family, "Consolas");
        assert!(c.warning.unwrap().contains("not monospace"));
    }

    #[test]
    fn nothing_usable_keeps_choice_and_warns() {
        let c = choose("Foo", &installed(&["Inter"]), &|_| false);
        assert_eq!(c.family, "Foo");
        assert!(c.warning.unwrap().contains("alignment"));
    }
}

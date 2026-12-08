//! Klipper-style regex action engine.
//!
//! Action rules pair a regular expression with a shell command. When copied
//! text matches a rule's pattern the command is offered to the user in the
//! popup's action bar; `%s` inside the command is replaced with the copied
//! text when the action runs.

use crate::error::{Error, Result};

/// A user-configurable rule mapping clipboard text to a shell command.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActionRule {
    /// Human-readable label shown in the action bar.
    pub description: String,
    /// Regular expression the copied text must match.
    pub pattern: String,
    /// Shell command template; `%s` is replaced with the copied text.
    pub command: String,
}

/// A rule that matched, ready to be shown in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionSpec {
    /// Human-readable label shown in the action bar.
    pub description: String,
    /// Shell command template; `%s` is replaced with the copied text.
    pub command: String,
}

/// Compiled set of action rules.
#[derive(Debug, Clone)]
pub struct Actions {
    rules: Vec<(regex::Regex, ActionRule)>,
}

impl Actions {
    /// Compile every rule's pattern, failing on invalid regexes.
    pub fn new(rules: Vec<ActionRule>) -> Result<Self> {
        let mut compiled = Vec::with_capacity(rules.len());
        for rule in rules {
            let re = regex::Regex::new(&rule.pattern).map_err(|source| Error::InvalidRule {
                rule: rule.pattern.clone(),
                source,
            })?;
            compiled.push((re, rule));
        }
        Ok(Self { rules: compiled })
    }

    /// The built-in rules used when the user configures none.
    pub fn default_rules() -> Vec<ActionRule> {
        vec![
            ActionRule {
                description: "Open URL in browser".to_string(),
                pattern: r"^https?://\S+$".to_string(),
                command: "xdg-open %s".to_string(),
            },
            ActionRule {
                description: "Compose email".to_string(),
                pattern: r"^[^\s@]+@[^\s@]+\.[^\s@]+$".to_string(),
                command: "xdg-open mailto:%s".to_string(),
            },
            ActionRule {
                description: "Open file or folder".to_string(),
                pattern: r"^/[A-Za-z0-9_./-]+$".to_string(),
                command: "xdg-open %s".to_string(),
            },
        ]
    }

    /// Build an [`Actions`] from the built-in default rules.
    pub fn with_defaults() -> Result<Self> {
        Self::new(Self::default_rules())
    }

    /// All rules whose pattern matches `text`, in configuration order.
    pub fn matches(&self, text: &str) -> Vec<ActionSpec> {
        // Clipboards deliver trailing newlines with text from terminals
        // (`xclip < url.txt`, copied command output); strip them before
        // matching, or an anchored pattern like the URL rule never fires.
        let text = text.trim_end_matches(['\n', '\r']);
        self.rules
            .iter()
            .filter(|(re, _)| re.is_match(text))
            .map(|(_, rule)| ActionSpec {
                description: rule.description.clone(),
                command: rule.command.clone(),
            })
            .collect()
    }
}

/// Replace every `%s` placeholder in `command` with `text`.
pub fn substitute(command: &str, text: &str) -> String {
    command.replace("%s", text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_rules_compile() {
        Actions::with_defaults().expect("default rules are valid");
    }

    #[test]
    fn url_rule_matches() {
        let actions = Actions::with_defaults().unwrap();
        let specs = actions.matches("https://example.com/page?q=1");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].description, "Open URL in browser");
        assert_eq!(specs[0].command, "xdg-open %s");
    }

    #[test]
    fn url_rule_rejects_embedded_urls() {
        let actions = Actions::with_defaults().unwrap();
        assert!(actions
            .matches("see https://example.com for details")
            .is_empty());
    }

    #[test]
    fn email_rule_matches() {
        let actions = Actions::with_defaults().unwrap();
        let specs = actions.matches("someone@example.org");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].description, "Compose email");
    }

    #[test]
    fn file_path_rule_matches() {
        let actions = Actions::with_defaults().unwrap();
        let specs = actions.matches("/home/user/Documents/report.pdf");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].description, "Open file or folder");
    }

    #[test]
    fn plain_text_matches_nothing() {
        let actions = Actions::with_defaults().unwrap();
        assert!(actions.matches("just some plain words").is_empty());
    }

    #[test]
    fn trailing_newline_still_matches_url() {
        // Terminals deliver a trailing newline with every copy; the action
        // bar must still offer the URL rule for that text.
        let actions = Actions::with_defaults().unwrap();
        let specs = actions.matches("https://example.com/docs\n");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].description, "Open URL in browser");
        assert_eq!(
            substitute(&specs[0].command, "https://example.com/docs\n"),
            "xdg-open https://example.com/docs\n"
        );
    }

    #[test]
    fn multiple_rules_can_match() {
        let rules = vec![
            ActionRule {
                description: "Short text".to_string(),
                pattern: r"^.{1,5}$".to_string(),
                command: "echo %s".to_string(),
            },
            ActionRule {
                description: "Contains a".to_string(),
                pattern: "a".to_string(),
                command: "echo 'got a: %s'".to_string(),
            },
        ];
        let actions = Actions::new(rules).unwrap();
        let specs = actions.matches("aba");
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].description, "Short text");
        assert_eq!(specs[1].description, "Contains a");
    }

    #[test]
    fn invalid_regex_reports_the_rule() {
        let err = Actions::new(vec![ActionRule {
            description: "broken".to_string(),
            pattern: "([unclosed".to_string(),
            command: "true".to_string(),
        }])
        .unwrap_err();
        assert!(matches!(err, Error::InvalidRule { ref rule, .. } if rule == "([unclosed"));
    }

    #[test]
    fn substitute_replaces_every_placeholder() {
        assert_eq!(
            substitute("xdg-open %s", "https://x.y"),
            "xdg-open https://x.y"
        );
        assert_eq!(
            substitute("echo %s --save %s.txt", "abc"),
            "echo abc --save abc.txt"
        );
        assert_eq!(substitute("no placeholder", "abc"), "no placeholder");
    }
}

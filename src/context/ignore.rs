//! `.dockerignore`

use super::normalize;
use super::pattern::Pattern;

#[derive(Debug, Default)]
pub(super) struct IgnoreList(Vec<Rule>);

#[derive(Debug)]
struct Rule {
    pattern: Pattern,
    /// Starts with `!`: includes what an earlier rule has excluded.
    includes: bool,
}

impl IgnoreList {
    /// The error names the line.
    pub(super) fn parse(content: &str) -> Result<Self, String> {
        let content = content.strip_prefix('\u{feff}').unwrap_or(content);
        let mut rules = Vec::new();
        for (index, line) in content.lines().enumerate() {
            if line.starts_with('#') {
                continue;
            }
            let line = line.trim();
            let (includes, text) = match line.strip_prefix('!') {
                Some(text) => (true, text.trim()),
                None => (false, line),
            };
            if text.is_empty() && !includes {
                continue;
            }
            let path = normalize(text);
            if path.is_empty() && includes {
                return Err(format!("line {}: '!' needs a pattern", index + 1));
            }
            let pattern = Pattern::parse(&path, true)
                .map_err(|error| format!("line {}: {error}", index + 1))?;
            rules.push(Rule { pattern, includes });
        }
        Ok(Self(rules))
    }

    /// Whether something below an ignored directory can still be included.
    pub(super) fn has_exceptions(&self) -> bool {
        self.0.iter().any(|rule| rule.includes)
    }

    /// The last rule that matches the path or one of its parents decides.
    pub(super) fn ignores(&self, path: &str) -> bool {
        let parents = path.match_indices('/').map(|(index, _)| &path[..index]);
        let candidates: Vec<&str> = parents.chain([path]).collect();
        self.0
            .iter()
            .rev()
            .find(|rule| candidates.iter().any(|path| rule.pattern.matches(path)))
            .is_some_and(|rule| !rule.includes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ignored(content: &str, paths: &[&str]) -> Vec<bool> {
        let list = IgnoreList::parse(content).unwrap();
        paths.iter().map(|path| list.ignores(path)).collect()
    }

    /// AC-008-2
    #[test]
    fn the_last_match_decides() {
        let paths = ["a.md", "README.md", "sub/a.md", "x"];
        assert_eq!(
            ignored("*.md\n!README.md", &paths),
            [true, false, false, false]
        );
        assert_eq!(
            ignored("!README.md\n*.md", &paths),
            [true, true, false, false]
        );
    }

    /// AC-008-3
    #[test]
    fn comments_and_blank_lines_are_skipped() {
        let content = "\u{feff}# *\r\n\r\n  \n**/tmp\r\n";
        assert_eq!(
            ignored(content, &["tmp", "a/b/tmp", "a/tmp/x", "tmpx", "# x"]),
            [true, true, true, false, false]
        );
    }

    #[test]
    fn a_directory_covers_its_content() {
        assert_eq!(
            ignored(
                "/a/../b/\n!b/keep",
                &["b", "b/x", "b/keep", "b/keep/x", "a"]
            ),
            [true, true, false, false, false]
        );
        assert!(IgnoreList::parse("[").unwrap_err().contains("line 1"));
        assert!(IgnoreList::parse("!").is_err());
    }
}

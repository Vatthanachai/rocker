//! Path patterns of `.dockerignore` and of `COPY`.

use std::iter::Peekable;
use std::str::Chars;

/// A pattern that has to match a whole path. Nothing but `**` matches a slash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Pattern(Vec<Token>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Character(char),
    /// `?`
    One,
    /// `*`
    Many,
    /// `[a-z]` or `[^a-z]`
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
    /// `**` followed by something: any number of directories.
    Directories,
    /// `**` at the end
    Everything,
}

impl Pattern {
    /// `**` only has its meaning if `deep` is set. Otherwise it is the same as
    /// `*`.
    pub(super) fn parse(text: &str, deep: bool) -> Result<Self, String> {
        let mut tokens = Vec::new();
        let mut input = text.chars().peekable();
        while let Some(character) = input.next() {
            tokens.push(match character {
                '*' if deep && input.next_if_eq(&'*').is_some() => {
                    input.next_if_eq(&'/');
                    if input.peek().is_some() {
                        Token::Directories
                    } else {
                        Token::Everything
                    }
                }
                '*' => Token::Many,
                '?' => Token::One,
                '[' => {
                    parse_class(&mut input).ok_or_else(|| format!("invalid pattern {text:?}"))?
                }
                '\\' => Token::Character(
                    input
                        .next()
                        .ok_or_else(|| format!("invalid pattern {text:?}"))?,
                ),
                _ => Token::Character(character),
            });
        }
        Ok(Self(tokens))
    }

    pub(super) fn matches(&self, path: &str) -> bool {
        let path: Vec<char> = path.chars().collect();
        // For every position whether the tokens so far can match up to it.
        let mut reached = vec![false; path.len() + 1];
        reached[0] = true;
        for token in &self.0 {
            let mut next = vec![false; path.len() + 1];
            for position in 0..=path.len() {
                if !reached[position] {
                    continue;
                }
                let rest = &path[position..];
                match token {
                    Token::Many => {
                        let end = rest.iter().position(|c| *c == '/').unwrap_or(rest.len());
                        next[position..=position + end].fill(true);
                    }
                    Token::Everything => next[position..].fill(true),
                    Token::Directories => {
                        next[position] = true;
                        for (index, _) in rest.iter().enumerate().filter(|(_, c)| **c == '/') {
                            next[position + index + 1] = true;
                        }
                    }
                    _ => {
                        next[position + usize::from(!rest.is_empty())] |=
                            rest.first().is_some_and(|c| token.matches_one(*c));
                    }
                }
            }
            reached = next;
        }
        reached[path.len()]
    }
}

impl Token {
    fn matches_one(&self, character: char) -> bool {
        match self {
            Self::Character(expected) => character == *expected,
            Self::One => character != '/',
            Self::Class { negated, ranges } => {
                let inside = ranges
                    .iter()
                    .any(|(first, last)| (*first..=*last).contains(&character));
                character != '/' && inside != *negated
            }
            Self::Many | Self::Directories | Self::Everything => false,
        }
    }
}

/// Reads what follows `[`.
fn parse_class(input: &mut Peekable<Chars<'_>>) -> Option<Token> {
    let negated = input.next_if_eq(&'^').is_some();
    let mut ranges = Vec::new();
    loop {
        let first = match input.next()? {
            ']' if !ranges.is_empty() => return Some(Token::Class { negated, ranges }),
            ']' | '-' => return None,
            '\\' => input.next()?,
            character => character,
        };
        let last = if input.next_if_eq(&'-').is_some() {
            match input.next()? {
                ']' | '-' => return None,
                '\\' => input.next()?,
                character => character,
            }
        } else {
            first
        };
        ranges.push((first, last));
    }
}

/// Whether text has characters with a special meaning in patterns.
pub(super) fn is_pattern(text: &str) -> bool {
    text.contains(['*', '?', '[', '\\'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_like_docker() {
        for (pattern, path, expected) in [
            ("a.md", "a.md", true),
            ("a.md", "b/a.md", false),
            ("*.md", "a.md", true),
            ("*.md", ".md", true),
            ("*.md", "b/a.md", false),
            ("*/a", "b/a", true),
            ("*", "a/b", false),
            ("a?c", "abc", true),
            ("a?c", "a/c", false),
            ("[a-c]x", "bx", true),
            ("[a-c]x", "dx", false),
            ("[^a-c]x", "dx", true),
            ("[^a]x", "/x", false),
            (r"\*", "*", true),
            (r"\*", "a", false),
            ("**/tmp", "tmp", true),
            ("**/tmp", "a/b/tmp", true),
            ("**/tmp", "a/btmp", false),
            ("a/**", "a/b/c", true),
            ("a/**", "b/a/c", false),
            ("**", "a/b", true),
            ("a/**/b", "a/b", true),
            ("a/**/b", "a/x/y/b", true),
            ("**/*.go", "x/y.go", true),
            ("", "a", false),
        ] {
            let matched = Pattern::parse(pattern, true).unwrap().matches(path);
            assert_eq!(matched, expected, "{pattern} {path}");
        }
        assert!(!Pattern::parse("**", false).unwrap().matches("a/b"));
    }

    #[test]
    fn rejects_broken_patterns() {
        for pattern in ["[", "[]", "[a", "[-a]", "[a-]", "\\"] {
            assert!(Pattern::parse(pattern, true).is_err(), "{pattern}");
        }
    }

    #[test]
    fn many_stars_do_not_take_forever() {
        let pattern = Pattern::parse(&"*a".repeat(50), true).unwrap();
        assert!(!pattern.matches(&"a".repeat(2000).replace("aa", "ab")));
    }
}

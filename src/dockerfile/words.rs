//! Quotes, escapes and variables, following the shell-like rules of Docker.

use std::iter::Peekable;
use std::str::Chars;

/// Text in which variables are replaced later.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Word(Vec<Part>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Literal(String),
    Variable {
        name: String,
        alternative: Option<Alternative>,
    },
}

/// `${name:-word}` and its relatives.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Alternative {
    /// `+` uses the word if the variable is set, `-` if it is not.
    when_set: bool,
    /// With `:` an empty variable counts as not set.
    empty_is_unset: bool,
    word: Word,
}

type Input<'a> = Peekable<Chars<'a>>;

impl Word {
    /// Removes quotes and finds the variables. The error says what is wrong.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut input = text.chars().peekable();
        parse_until(&mut input, None)
    }

    /// Text that is used as it is.
    pub fn literal(text: &str) -> Self {
        Self(vec![Part::Literal(text.to_owned())])
    }

    /// Replaces the variables. Unknown ones are empty.
    pub fn expand(&self, lookup: &dyn Fn(&str) -> Option<String>) -> String {
        let mut text = String::new();
        for part in &self.0 {
            match part {
                Part::Literal(literal) => text += literal,
                Part::Variable {
                    name,
                    alternative: None,
                } => text += &lookup(name).unwrap_or_default(),
                Part::Variable {
                    name,
                    alternative: Some(alternative),
                } => {
                    let value = lookup(name)
                        .filter(|value| !(alternative.empty_is_unset && value.is_empty()));
                    text += &match (value, alternative.when_set) {
                        (Some(value), false) => value,
                        (Some(_), true) | (None, false) => alternative.word.expand(lookup),
                        (None, true) => String::new(),
                    };
                }
            }
        }
        text
    }
}

fn push(parts: &mut Vec<Part>, character: char) {
    match parts.last_mut() {
        Some(Part::Literal(text)) => text.push(character),
        _ => parts.push(Part::Literal(character.to_string())),
    }
}

/// Reads up to `end`, which is consumed, or to the end of the input.
fn parse_until(input: &mut Input<'_>, end: Option<char>) -> Result<Word, String> {
    let mut parts = Vec::new();
    loop {
        let Some(character) = input.next() else {
            return match end {
                Some(_) => Err("missing '}'".to_owned()),
                None => Ok(Word(parts)),
            };
        };
        match character {
            _ if Some(character) == end => return Ok(Word(parts)),
            '\'' => loop {
                match input.next() {
                    Some('\'') => break,
                    Some(character) => push(&mut parts, character),
                    None => return Err("missing closing single quote".to_owned()),
                }
            },
            '"' => loop {
                match input.next() {
                    Some('"') => break,
                    Some('$') => parts.push(parse_variable(input)?),
                    Some('\\') => match input.peek() {
                        Some('"' | '$' | '\\') => {
                            push(&mut parts, input.next().unwrap_or_default());
                        }
                        _ => push(&mut parts, '\\'),
                    },
                    Some(character) => push(&mut parts, character),
                    None => return Err("missing closing double quote".to_owned()),
                }
            },
            '$' => parts.push(parse_variable(input)?),
            '\\' => push(&mut parts, input.next().unwrap_or('\\')),
            _ => push(&mut parts, character),
        }
    }
}

fn is_name(character: char) -> bool {
    character == '_' || character.is_ascii_alphanumeric()
}

/// Reads what follows `$`.
fn parse_variable(input: &mut Input<'_>) -> Result<Part, String> {
    let braces = input.next_if_eq(&'{').is_some();
    let mut name = String::new();
    if input.peek().is_some_and(char::is_ascii_digit) {
        // As in a shell, `$10` is `$1` followed by a zero.
        name.extend(input.next());
    } else {
        while let Some(character) = input.next_if(|character| is_name(*character)) {
            name.push(character);
        }
    }
    let variable = |alternative| {
        Ok(Part::Variable {
            name: name.clone(),
            alternative,
        })
    };
    if !braces {
        return if name.is_empty() {
            Ok(Part::Literal("$".to_owned()))
        } else {
            variable(None)
        };
    }
    if name.is_empty() {
        return Err("bad substitution: '${' without a variable name".to_owned());
    }
    let empty_is_unset = input.next_if_eq(&':').is_some();
    match input.next() {
        Some('}') if !empty_is_unset => variable(None),
        Some(operator @ ('-' | '+')) => variable(Some(Alternative {
            when_set: operator == '+',
            empty_is_unset,
            word: parse_until(input, Some('}'))?,
        })),
        Some(operator) => {
            let colon = if empty_is_unset { ":" } else { "" };
            Err(format!(
                "'${{{name}{colon}{operator}...}}' is not supported, only ':-', '-', ':+' and '+' are"
            ))
        }
        None => Err("missing '}'".to_owned()),
    }
}

/// Splits at white space outside quotes. Quotes and escapes are kept.
pub(super) fn split(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        match (quote, character) {
            (None, _) if character.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                continue;
            }
            (None, '\'' | '"') => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            (None | Some('"'), '\\') => {
                word.push(character);
                word.extend(characters.next());
                continue;
            }
            _ => {}
        }
        word.push(character);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(text: &str) -> Result<String, String> {
        let lookup = |name: &str| match name {
            "v" => Some("value".to_owned()),
            "e" => Some(String::new()),
            _ => None,
        };
        Word::parse(text).map(|word| word.expand(&lookup))
    }

    #[test]
    fn replaces_variables() {
        for (text, expected) in [
            ("plain", "plain"),
            ("$v", "value"),
            ("a${v}b", "avalueb"),
            ("$v-$none.", "value-."),
            ("${v:-x}|${e:-x}|${none:-x}", "value|x|x"),
            ("${v-x}|${e-x}|${none-x}", "value||x"),
            ("${v:+x}|${e:+x}|${none:+x}", "x||"),
            ("${v+x}|${e+x}|${none+x}", "x|x|"),
            ("${none:-${v}}", "value"),
            ("${none:-a b}", "a b"),
            ("${none:-'}'}", "}"),
            ("$", "$"),
            ("a$ b", "a$ b"),
            ("$1x", "x"),
        ] {
            assert_eq!(expand(text).unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn handles_quotes_and_escapes() {
        for (text, expected) in [
            (r"'$v'", "$v"),
            (r#""$v""#, "value"),
            (r"\$v", "$v"),
            (r#""\$v \" \\ \n""#, r#"$v " \ \n"#),
            (r"a\ b", "a b"),
            (r#"a"b c"'d e'"#, "ab cd e"),
            ("\\", "\\"),
        ] {
            assert_eq!(expand(text).unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn rejects_what_it_does_not_know() {
        for text in [
            "${v", "${", "${}", "${v:?x}", "${v?x}", "${v#x}", "${v%x}", "${v/a/b}", "${v:}",
            "${v:-x", "'a", "\"a",
        ] {
            assert!(expand(text).is_err(), "{text}");
        }
    }

    #[test]
    fn splits_outside_quotes() {
        assert_eq!(
            split(r#" a="b c"  d='e f' g\ h "#),
            [r#"a="b c""#, "d='e f'", r"g\ h"]
        );
        assert!(split("  ").is_empty());
    }
}

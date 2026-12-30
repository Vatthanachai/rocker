//! Changes of file modes, as written for `chmod`.

use serde::{Deserialize, Serialize};

/// New mode of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModeChange {
    Exact(u32),
    Symbolic(Vec<Clause>),
}

/// For example `go+rX`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clause {
    /// All bits of the affected classes.
    classes: u32,
    operator: Operator,
    /// Bits for every class.
    bits: u32,
    /// `X`: execute permission for directories and for files that already have
    /// some.
    conditional_execute: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Operator {
    Add,
    Remove,
    Set,
}

const USER: u32 = 0o4700;
const GROUP: u32 = 0o2070;
const OTHER: u32 = 0o0007;
const STICKY: u32 = 0o1000;

impl ModeChange {
    /// Reads an octal mode or clauses separated by commas. Returns `None` if the
    /// text is neither.
    pub fn parse(text: &str) -> Option<Self> {
        if text.starts_with(|c: char| c.is_ascii_digit()) {
            let digits = text.bytes().all(|b| matches!(b, b'0'..=b'7'));
            let mode = u32::from_str_radix(text, 8).ok()?;
            return (digits && mode <= 0o7777).then_some(Self::Exact(mode));
        }
        let clauses: Option<Vec<Vec<Clause>>> = text.split(',').map(parse_clause).collect();
        clauses.map(|clauses| Self::Symbolic(clauses.concat()))
    }

    /// Mode of the directories that are made for a copy. Clauses change what a
    /// file had before, which these have not.
    pub(super) fn of_new_directory(&self) -> Option<u32> {
        match self {
            Self::Exact(mode) => Some(mode & 0o777),
            Self::Symbolic(_) => None,
        }
    }

    pub(super) fn apply(&self, mode: u32, is_directory: bool) -> u32 {
        let clauses = match self {
            Self::Exact(mode) => return *mode,
            Self::Symbolic(clauses) => clauses,
        };
        clauses.iter().fold(mode & 0o7777, |mode, clause| {
            let mut bits = clause.bits;
            if clause.conditional_execute && (is_directory || mode & 0o111 != 0) {
                bits |= 0o111;
            }
            let bits = bits & clause.classes;
            match clause.operator {
                Operator::Add => mode | bits,
                Operator::Remove => mode & !bits,
                Operator::Set => mode & !clause.classes | bits,
            }
        })
    }
}

/// One clause may have several operators, as in `u+r-w`.
fn parse_clause(text: &str) -> Option<Vec<Clause>> {
    let start = text.find(['+', '-', '='])?;
    let mut classes = 0;
    for class in text[..start].chars() {
        classes |= match class {
            'u' => USER,
            'g' => GROUP,
            'o' => OTHER,
            'a' => USER | GROUP | OTHER | STICKY,
            _ => return None,
        };
    }
    if start == 0 {
        classes = USER | GROUP | OTHER | STICKY;
    }

    let mut clauses: Vec<Clause> = Vec::new();
    for character in text[start..].chars() {
        let operator = match character {
            '+' => Some(Operator::Add),
            '-' => Some(Operator::Remove),
            '=' => Some(Operator::Set),
            _ => None,
        };
        if let Some(operator) = operator {
            clauses.push(Clause {
                classes,
                operator,
                bits: 0,
                conditional_execute: false,
            });
            continue;
        }
        let clause = clauses.last_mut()?;
        match character {
            'r' => clause.bits |= 0o444,
            'w' => clause.bits |= 0o222,
            'x' => clause.bits |= 0o111,
            's' => clause.bits |= 0o6000,
            't' => {
                clause.bits |= STICKY;
                clause.classes |= STICKY;
            }
            'X' => clause.conditional_execute = true,
            _ => return None,
        }
    }
    Some(clauses)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_modes() {
        for (change, mode, is_directory, expected) in [
            ("750", 0o644, false, 0o750),
            ("0644", 0o777, false, 0o644),
            ("4755", 0o644, false, 0o4755),
            // AC-007-17
            ("u=rwX,go=rX", 0o600, false, 0o644),
            ("u=rwX,go=rX", 0o600, true, 0o755),
            ("u=rwX,go=rX", 0o711, false, 0o755),
            ("+x", 0o644, false, 0o755),
            ("a-w", 0o666, false, 0o444),
            ("u+x-w,o=", 0o666, false, 0o560),
            ("u+s", 0o755, false, 0o4755),
            ("g+s", 0o755, false, 0o2755),
            ("+t", 0o755, true, 0o1755),
            ("o=t", 0o755, true, 0o1750),
            ("g=", 0o2775, false, 0o705),
        ] {
            let parsed = ModeChange::parse(change).unwrap();
            let actual = parsed.apply(mode, is_directory);
            assert_eq!(actual, expected, "{change} {mode:o}: {actual:o}");
        }
    }

    #[test]
    fn rejects_other_text() {
        for text in [
            "", "9", "888", "77777", "rwx", "u", "z+x", "u+z", "u=r,", "u r",
        ] {
            assert_eq!(ModeChange::parse(text), None, "{text}");
        }
    }
}

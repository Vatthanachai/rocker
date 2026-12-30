//! Names of containers.

use std::collections::HashSet;

use crate::error::Error;
use crate::store::{StoreError, random_bytes};

const ADJECTIVES: [&str; 16] = [
    "amber", "bold", "brisk", "calm", "clever", "eager", "gentle", "happy", "keen", "lucky",
    "mellow", "nimble", "proud", "quiet", "sunny", "witty",
];
const NOUNS: [&str; 16] = [
    "badger", "comet", "falcon", "fern", "harbor", "heron", "lantern", "maple", "otter", "pebble",
    "raven", "river", "spruce", "summit", "tiger", "willow",
];

/// Accepts what Docker accepts.
pub(super) fn check(name: &str) -> Result<(), Error> {
    let mut bytes = name.bytes();
    let valid = bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name.len() >= 2
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidContainerName(name.to_owned()))
    }
}

/// Makes up a name that is not taken.
pub(super) fn generate(taken: &HashSet<&str>) -> Result<String, StoreError> {
    let mut suffix = String::new();
    loop {
        let mut random = [0_u8; 3];
        random_bytes(&mut random)?;
        let adjective = ADJECTIVES[usize::from(random[0]) % ADJECTIVES.len()];
        let noun = NOUNS[usize::from(random[1]) % NOUNS.len()];
        let name = format!("{adjective}_{noun}{suffix}");
        if !taken.contains(name.as_str()) {
            return Ok(name);
        }
        // Grows with every collision, so this ends for any number of names.
        suffix += &random[2].to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_names() {
        for name in ["web", "Web-1", "a.b_c", "0a"] {
            assert!(check(name).is_ok(), "{name}");
        }
        for name in ["", "a", "-web", "_web", "a b", "a/b", "ชื่อ", "a\n"] {
            assert!(check(name).is_err(), "{name}");
        }
    }

    #[test]
    fn generated_names_are_valid_and_free() {
        let mut names: Vec<String> = Vec::new();
        for _ in 0..600 {
            let taken = names.iter().map(String::as_str).collect();
            let name = generate(&taken).unwrap();
            check(&name).unwrap();
            assert!(!names.contains(&name));
            names.push(name);
        }
    }
}

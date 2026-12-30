//! Splits a Dockerfile into instructions.

use super::Problem;
use super::words;

/// One instruction with its continuation lines joined.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Line {
    /// Line in the file where it starts, counted from 1.
    pub number: usize,
    pub text: String,
}

#[derive(Debug, Default)]
pub(super) struct Lines {
    pub instructions: Vec<Line>,
    pub problems: Vec<Problem>,
    pub warnings: Vec<Problem>,
}

pub(super) fn split(content: &str) -> Lines {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut result = Lines::default();
    let mut lines = content
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line));
    let mut may_be_directive = true;
    while let Some((number, line)) = lines.next() {
        let line = line.trim();
        if let Some(comment) = line.strip_prefix('#') {
            may_be_directive = may_be_directive && check_directive(number, comment, &mut result);
            continue;
        }
        may_be_directive = false;
        if line.is_empty() {
            continue;
        }

        let mut text = String::new();
        let mut current = Some(line);
        while let Some(part) = current {
            match part.trim_end().strip_suffix('\\') {
                Some(part) => {
                    text += part;
                    current = lines.by_ref().map(|(_, line)| line).find(|line| {
                        !line.trim().is_empty() && !line.trim_start().starts_with('#')
                    });
                }
                None => {
                    text += part;
                    current = None;
                }
            }
        }
        let text = text.trim().to_owned();

        for document in here_documents(&text) {
            result.problems.push(Problem::unsupported(
                number,
                format!("here-document <<{}", document.name),
            ));
            // Skipped, because its content would look like wrong instructions.
            let end = lines.by_ref().find(|(_, line)| {
                let line = if document.strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                line == document.name
            });
            if end.is_none() {
                let message = format!("here-document <<{} is not closed", document.name);
                result.problems.push(Problem::new(number, message));
            }
        }
        if !text.is_empty() {
            result.instructions.push(Line { number, text });
        }
    }
    result
}

/// Handles `# name=value` at the start of the file. Returns whether the next
/// line can be one too.
fn check_directive(number: usize, comment: &str, result: &mut Lines) -> bool {
    let Some((name, value)) = comment.split_once('=') else {
        return false;
    };
    let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
    match name.as_str() {
        "syntax" | "check" => {
            let message = format!("the directive '# {name}=' has no effect");
            result.warnings.push(Problem::new(number, message));
        }
        "escape" if value != "\\" => {
            let what = format!("'# escape={value}'");
            result.problems.push(Problem::unsupported(number, what));
        }
        "escape" => {}
        _ => return false,
    }
    true
}

struct HereDocument {
    name: String,
    strip_tabs: bool,
}

/// Finds `<<NAME` in instructions that can have one.
fn here_documents(text: &str) -> Vec<HereDocument> {
    let instruction = text.split_whitespace().next().unwrap_or_default();
    let (instruction, text) = match instruction.to_ascii_uppercase().as_str() {
        "ONBUILD" => {
            let rest = text[instruction.len()..].trim_start();
            (rest.split_whitespace().next().unwrap_or_default(), rest)
        }
        _ => (instruction, text),
    };
    if !["RUN", "COPY", "ADD"].contains(&instruction.to_ascii_uppercase().as_str()) {
        return Vec::new();
    }
    words::split(text)
        .iter()
        .filter_map(|word| {
            let word = word.trim_start_matches(|c: char| c.is_ascii_digit());
            let name = word.strip_prefix("<<")?;
            let (strip_tabs, name) = match name.strip_prefix('-') {
                Some(name) => (true, name),
                None => (false, name),
            };
            let name = name.replace(['"', '\''], "");
            let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
            (valid && !name.contains('<')).then_some(HereDocument { name, strip_tabs })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(content: &str) -> Vec<(usize, String)> {
        let lines = split(content);
        assert!(lines.problems.is_empty(), "{:?}", lines.problems);
        lines
            .instructions
            .into_iter()
            .map(|line| (line.number, line.text))
            .collect()
    }

    fn line(number: usize, text: &str) -> (usize, String) {
        (number, text.to_owned())
    }

    #[test]
    fn joins_continued_lines() {
        let content = "\u{feff}# comment\n\n  FROM a  \nRUN x \\\n  # inside\n\n   && y \\  \n z\nRUN w # kept\n";
        assert_eq!(
            texts(content),
            [
                line(3, "FROM a"),
                line(4, "RUN x    && y  z"),
                line(9, "RUN w # kept"),
            ]
        );
        // Windows line ends, and a file that stops in the middle.
        assert_eq!(
            texts("FROM a\r\nRUN x \\\r\n y\r\nRUN z \\"),
            [line(1, "FROM a"), line(2, "RUN x  y"), line(4, "RUN z")]
        );
    }

    #[test]
    fn directives_only_count_at_the_start() {
        let lines = split("# syntax=docker/dockerfile:1\n# escape=`\n# Check=skip=all\nFROM a\n");
        assert_eq!(lines.warnings.len(), 2);
        assert_eq!(lines.problems.len(), 1);
        assert_eq!(lines.problems[0].line, 2);
        for content in [
            "# note\n# escape=`\nFROM a",
            "\n# escape=`",
            "FROM a\n# escape=`",
        ] {
            assert!(split(content).problems.is_empty(), "{content}");
        }
        assert!(split("# escape=\\\nFROM a").problems.is_empty());
    }

    #[test]
    fn here_documents_are_skipped() {
        let content =
            "FROM a\nRUN <<EOF\nNOPE\nEOF\nCOPY <<-'A' <<B /x\n\tone\n\tA\ntwo\nB\nUSER x";
        let lines = split(content);
        let numbers: Vec<usize> = lines.problems.iter().map(|problem| problem.line).collect();
        assert_eq!(numbers, [2, 5, 5]);
        assert_eq!(lines.instructions.last().unwrap().text, "USER x");
        // Never closed.
        assert_eq!(split("RUN <<EOF\nx").problems.len(), 2);
    }

    #[test]
    fn shifts_and_strings_are_not_here_documents() {
        for content in [
            "RUN echo $((1<<2))",
            "RUN echo \"a <<b\"",
            "RUN cat <<<word",
            "RUN x << 1",
            "ENV A=<<EOF",
        ] {
            assert!(split(content).problems.is_empty(), "{content}");
        }
    }
}

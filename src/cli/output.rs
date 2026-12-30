//! Text for humans: tables, sizes and ages, written the way Docker does it.

use std::io::{self, Write};

use crate::store::{ContainerState, Status};

/// Prints rows with aligned columns. The first row is the header.
pub(super) fn print_table<const N: usize>(rows: &[[String; N]]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(format_table(rows).as_bytes())
}

fn format_table<const N: usize>(rows: &[[String; N]]) -> String {
    let mut widths = [0; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut text = String::new();
    for row in rows {
        let mut line = String::new();
        for (width, cell) in widths.iter().zip(row) {
            line += &format!("{cell:<width$}   ");
        }
        text += line.trim_end();
        text.push('\n');
    }
    text
}

/// Decimal size with three significant digits, for example `8.81MB`.
pub(super) fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];
    if bytes < 1000 {
        return format!("{bytes}B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    // 999.5 would be rounded up to 1000.
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    let decimals = match value {
        v if v < 9.995 => 2,
        v if v < 99.95 => 1,
        _ => 0,
    };
    let text = format!("{value:.decimals$}");
    let text = if decimals > 0 {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    format!("{text}{}", UNITS[unit])
}

/// Start of a command in quotes. Control characters are escaped, because they
/// could change the terminal.
pub(super) fn command(argv: &[String]) -> String {
    const LONGEST: usize = 20;
    let full = argv.join(" ").escape_debug().to_string();
    if full.chars().count() <= LONGEST {
        return format!("\"{full}\"");
    }
    let start: String = full.chars().take(LONGEST - 1).collect();
    format!("\"{start}…\"")
}

/// State of a container, for example `Exited (3) 2 minutes ago`.
pub(super) fn status(state: &ContainerState, now: jiff::Timestamp) -> String {
    match state.status {
        Status::Created => "Created".to_owned(),
        Status::Running => match state.started_at {
            Some(started) => format!("Up {}", duration(started, now)),
            None => "Up".to_owned(),
        },
        Status::Exited => {
            let mut text = "Exited".to_owned();
            if let Some(code) = state.exit_code {
                text += &format!(" ({code})");
            }
            if let Some(finished) = state.finished_at {
                text += &format!(" {}", age(finished, now));
            }
            text
        }
    }
}

/// How long ago something happened, for example `3 minutes ago`.
pub(super) fn age(then: jiff::Timestamp, now: jiff::Timestamp) -> String {
    format!("{} ago", duration(then, now))
}

/// Rough length of time, for example `About an hour`.
pub(super) fn duration(from: jiff::Timestamp, to: jiff::Timestamp) -> String {
    let seconds = to.as_second().saturating_sub(from.as_second()).max(0);
    let (minutes, hours) = (seconds / 60, (seconds + 1800) / 3600);
    let days = hours / 24;
    match () {
        () if seconds < 1 => "Less than a second".to_owned(),
        () if seconds == 1 => "1 second".to_owned(),
        () if seconds < 60 => format!("{seconds} seconds"),
        () if minutes == 1 => "About a minute".to_owned(),
        () if minutes < 60 => format!("{minutes} minutes"),
        () if hours == 1 => "About an hour".to_owned(),
        () if hours < 48 => format!("{hours} hours"),
        () if days < 14 => format!("{days} days"),
        () if days < 60 => format!("{} weeks", days / 7),
        () if days < 730 => format!("{} months", days / 30),
        () => format!("{} years", days / 365),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_columns() {
        let rows = [["A", "LONG"], ["value", "x"]].map(|row| row.map(str::to_owned));
        assert_eq!(format_table(&rows), "A       LONG\nvalue   x\n");
    }

    #[test]
    fn sizes_have_three_digits() {
        for (bytes, text) in [
            (0, "0B"),
            (999, "999B"),
            (1000, "1kB"),
            (8_812_345, "8.81MB"),
            (99_960_000, "100MB"),
            (999_600, "1MB"),
            (123_400_000, "123MB"),
            (100_000_000, "100MB"),
            (2_500_000_000, "2.5GB"),
        ] {
            assert_eq!(size(bytes), text);
        }
    }

    #[test]
    fn commands_are_short_and_harmless() {
        let command = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
            super::command(&argv)
        };
        assert_eq!(command(&["sh", "-c", "exit 3"]), "\"sh -c exit 3\"");
        assert_eq!(
            command(&["12345678901234567890"]),
            "\"12345678901234567890\""
        );
        assert_eq!(
            command(&["123456789012345678901"]),
            "\"1234567890123456789…\""
        );
        assert_eq!(command(&["\x1b[2J\n"]), "\"\\u{1b}[2J\\n\"");
    }

    #[test]
    fn states_read_like_docker() {
        let now: jiff::Timestamp = "2026-12-30T12:00:00Z".parse().unwrap();
        let then = Some("2026-12-30T11:58:00Z".parse().unwrap());
        let mut state = ContainerState::created();
        assert_eq!(status(&state, now), "Created");
        state.status = Status::Running;
        state.started_at = then;
        assert_eq!(status(&state, now), "Up 2 minutes");
        state.status = Status::Exited;
        state.finished_at = then;
        state.exit_code = Some(3);
        assert_eq!(status(&state, now), "Exited (3) 2 minutes ago");
    }

    #[test]
    fn ages_are_rounded_like_docker() {
        let now: jiff::Timestamp = "2026-12-30T12:00:00Z".parse().unwrap();
        for (seconds, text) in [
            (0, "Less than a second ago"),
            (1, "1 second ago"),
            (59, "59 seconds ago"),
            (60, "About a minute ago"),
            (3 * 60, "3 minutes ago"),
            (3600, "About an hour ago"),
            (47 * 3600, "47 hours ago"),
            (3 * 86400, "3 days ago"),
            (20 * 86400, "2 weeks ago"),
            (90 * 86400, "3 months ago"),
            (800 * 86400, "2 years ago"),
            // The clock was set back.
            (-60, "Less than a second ago"),
        ] {
            let then = jiff::Timestamp::from_second(now.as_second() - seconds).unwrap();
            assert_eq!(age(then, now), text);
        }
    }
}

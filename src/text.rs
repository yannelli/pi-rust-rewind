//! The words that people read.

use std::collections::HashMap;

use pi_ext_sdk::style;

use crate::engine::path::RelPath;
use crate::engine::plan::{Counts, Left};
use crate::engine::restore::Report;
use crate::history::{Checkpoint, UserMessage};

/// How many names the list of a turn shows.
const NAMES: usize = 2;
/// The columns of a message in the list at least and at most.
const MESSAGE: (usize, usize) = (24, 100);

pub fn files(count: usize) -> String {
    match count {
        1 => "1 file".to_owned(),
        count => format!("{count} files"),
    }
}

/// For example `2 changed, 1 deleted`.
pub fn counts(counts: Counts) -> String {
    let parts = [
        (counts.changed, "changed"),
        (counts.created, "created"),
        (counts.deleted, "deleted"),
    ];
    let parts = parts.into_iter().filter(|(count, _)| *count > 0);
    let parts: Vec<String> = parts
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    match parts.is_empty() {
        true => "only directories".to_owned(),
        false => parts.join(", "),
    }
}

/// How long ago `then` was, both in Unix milliseconds.
pub fn age(then: u64, now: u64) -> String {
    let minutes = now.saturating_sub(then) / 60_000;
    match (minutes, minutes / 60, minutes / (24 * 60)) {
        (0, ..) => "just now".to_owned(),
        (minutes, 0, _) => format!("{minutes} min ago"),
        (_, hours, 0) => format!("{hours} h ago"),
        (.., 1) => "1 day ago".to_owned(),
        (.., days) => format!("{days} days ago"),
    }
}

/// What the turns after one message changed, for example `3 files: src/a.rs, src/b.rs, …`.
pub fn changes(checkpoints: &[Checkpoint]) -> String {
    let count: usize = checkpoints.iter().map(|checkpoint| checkpoint.count).sum();
    let mut names: Vec<&str> = Vec::new();
    let mut is_complete = true;
    for checkpoint in checkpoints {
        is_complete &= checkpoint.files.len() >= checkpoint.count;
        names.extend(checkpoint.files.iter().map(String::as_str));
    }
    names.sort_unstable();
    names.dedup();
    // Two runs can change the same file. The names tell when they are complete.
    let count = if is_complete { names.len() } else { count };
    if count == 0 {
        return "no file changes".to_owned();
    }
    let more = if count > NAMES { ", …" } else { "" };
    names.truncate(NAMES);
    if names.is_empty() {
        return files(count);
    }
    format!("{}: {}{more}", files(count), one_line(&names.join(", ")))
}

/// One line of the message list: the message, how long ago it was, and what its turn changed.
pub fn message_option(
    message: &UserMessage,
    checkpoints: &[Checkpoint],
    now: u64,
    width: usize,
) -> String {
    let first_line = message
        .text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty());
    let text = one_line(first_line.unwrap_or("(no text)"));
    let mut details = changes(checkpoints);
    if let Some(at) = message.at {
        details = format!("{}, {details}", age(at, now));
    }
    let room = width.saturating_sub(style::visible_width(&details) + 3);
    let text = style::truncate(&text, room.clamp(MESSAGE.0, MESSAGE.1));
    format!("{text} ({details})")
}

/// Without control characters, which a file name and a message can have.
fn one_line(text: &str) -> String {
    let plain = |c: char| if c.is_control() { ' ' } else { c };
    text.chars().map(plain).collect()
}

/// Makes the options of a dialog different, because pi answers with the text.
pub fn number_equal(options: &mut [String]) {
    // Every label, even a generated one, can be the base of a later duplicate.
    let mut next: HashMap<&str, usize> = HashMap::with_capacity(options.len());
    for option in options {
        if let Some((&base, &start)) = next.get_key_value(option.as_str()) {
            let mut number = start;
            loop {
                *option = format!("{base} #{number}");
                number += 1;
                if !next.contains_key(option.as_str()) {
                    break;
                }
            }
            next.insert(base, number);
        }
        next.insert(option, 2);
    }
}

/// The notice after a restore.
pub fn restored(report: &Report) -> String {
    let mut text = format!("Files restored: {}.", counts(report.counts));
    if let Some((path, why)) = report.left.first() {
        let count = report.left.len();
        let stay = if count == 1 {
            "path stays as it is"
        } else {
            "paths stay as they are"
        };
        text.push_str(&format!(" {count} {stay}: "));
        text.push_str(&left(path, *why));
        text.push_str(if count > 1 { ", …" } else { "." });
    }
    text
}

fn left(path: &RelPath, why: Left) -> String {
    let why = match why {
        Left::UncoveredNow => "it is excluded, too large, or unreadable now",
        Left::UncoveredThen => "the checkpoint does not cover it",
        Left::HoldsUncovered => "it is a directory with files that no checkpoint covers",
    };
    format!("{} ({why})", one_line(&path.to_string()))
}

/// The notice after a restore that a crash cut off was finished or undone.
pub fn recovered(kept: &[RelPath]) -> String {
    match kept.first() {
        None => String::new(),
        Some(first) => format!(
            " {} changed since then and stayed as it is, for example {}.",
            files(kept.len()),
            one_line(&first.to_string())
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        let minute = 60_000;
        let cases = [
            (0, "just now"),
            (1, "1 min ago"),
            (59, "59 min ago"),
            (60, "1 h ago"),
            (24 * 60, "1 day ago"),
            (24 * 60 * 3, "3 days ago"),
        ];
        for (minutes, text) in cases {
            assert_eq!(age(1_000, 1_000 + minutes * minute), text);
        }
        assert_eq!(age(5, 1), "just now");
    }

    #[test]
    fn options_fit_and_differ() {
        let message = |text: &str| UserMessage {
            id: "x".into(),
            text: text.into(),
            at: Some(0),
        };
        let line = message_option(&message("\n  fix\tit \nmore"), &[], 120_000, 80);
        assert_eq!(line, "fix it (2 min ago, no file changes)");
        let long = message_option(&message(&"word ".repeat(60)), &[], 0, 60);
        assert_eq!(style::visible_width(&long), 60, "{long}");
        assert_eq!(
            message_option(&message(""), &[], 0, 80),
            "(no text) (just now, no file changes)"
        );
        let mut options = ["a", "b", "a", "a"].map(str::to_owned);
        number_equal(&mut options);
        assert_eq!(options, ["a", "b", "a #2", "a #3"]);
    }

    #[test]
    fn numbering_skips_used_suffixes_and_numbers_them_in_turn() {
        let mut options = [
            "a", "a #2", "a", "a #3", "a #2 #2", "a #2", "a #3", "a", "a #2 #2",
        ]
        .map(str::to_owned);
        number_equal(&mut options);
        assert_eq!(
            options,
            [
                "a",
                "a #2",
                "a #3",
                "a #3 #2",
                "a #2 #2",
                "a #2 #3",
                "a #3 #3",
                "a #4",
                "a #2 #2 #2",
            ]
        );
    }

    #[test]
    fn many_equal_options_keep_their_order() {
        let mut options = vec!["again".to_owned(); 10_000];
        number_equal(&mut options);
        assert_eq!(options[0], "again");
        for (at, option) in options.iter().enumerate().skip(1) {
            assert_eq!(option, &format!("again #{}", at + 1));
        }
    }

    #[test]
    fn restores_name_what_stays() {
        let path = RelPath::parse(b"a.env").unwrap();
        let mut report = Report {
            counts: Counts {
                changed: 2,
                created: 0,
                deleted: 1,
            },
            ..Report::default()
        };
        assert_eq!(restored(&report), "Files restored: 2 changed, 1 deleted.");
        report.left.push((path, Left::UncoveredThen));
        let text = restored(&report);
        assert!(text.ends_with("1 path stays as it is: a.env (the checkpoint does not cover it)."));
    }
}

//! The quick-add bar's text: a title, with any of `p1` to `p4`, `#project`, `@label` and a due date among its words.

use crate::model::Date;

/// A task as the quick-add bar wrote it. The project is its name as written; the API finds it.
#[derive(Debug, PartialEq, Eq)]
pub struct QuickTask {
    pub title: String,
    pub priority: Option<i64>,
    pub project: Option<String>,
    pub labels: Vec<String>,
    pub due: Option<Date>,
}

/// Reads the bar's text. Its words are, in any order:
/// - `p1` to `p4`: the priority;
/// - `#name`: the project, `_` or `-` standing for a space in its name (`#side_project`);
/// - `@name`: a label, as many as given;
/// - `today`, `tomorrow` or `YYYY-MM-DD`: the due date;
/// - anything else: the title, its words joined by one space.
///
/// When one is given twice, the last counts. A `#` or `@` alone is a word of the title.
///
/// # Errors
/// A `YYYY-MM-DD` that is no day of the calendar. An empty title is the model's to refuse.
pub fn parse(text: &str) -> anyhow::Result<QuickTask> {
    let mut task = QuickTask {
        title: String::new(),
        priority: None,
        project: None,
        labels: Vec::new(),
        due: None,
    };
    let mut title: Vec<&str> = Vec::new();
    for word in text.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        if let Some(priority) = priority(&lower) {
            task.priority = Some(priority);
        } else if let Some(name) = word.strip_prefix('#').filter(|n| !n.is_empty()) {
            task.project = Some(name.to_owned());
        } else if let Some(name) = word.strip_prefix('@').filter(|n| !n.is_empty()) {
            if !task.labels.iter().any(|l| l == name) {
                task.labels.push(name.to_owned());
            }
        } else if lower == "today" || lower == "tomorrow" || looks_like_a_date(word) {
            task.due = Some(lower.parse()?);
        } else {
            title.push(word);
        }
    }
    task.title = title.join(" ");
    Ok(task)
}

fn priority(word: &str) -> Option<i64> {
    match word {
        "p1" => Some(1),
        "p2" => Some(2),
        "p3" => Some(3),
        "p4" => Some(4),
        _ => None,
    }
}

/// `NNNN-NN-NN`: meant as a date, so one that isn't a day is refused rather than kept in the title.
fn looks_like_a_date(word: &str) -> bool {
    word.len() == 10
        && word.bytes().enumerate().all(|(at, b)| match at {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// A project's name as `#name` may write it: case, `_` and `-` aside.
pub fn same_project(written: &str, name: &str) -> bool {
    let fold = |text: &str| -> String {
        text.chars()
            .map(|c| if c == '_' || c == '-' { ' ' } else { c })
            .collect::<String>()
            .to_lowercase()
    };
    fold(written) == fold(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(title: &str) -> QuickTask {
        QuickTask {
            title: title.to_owned(),
            priority: None,
            project: None,
            labels: Vec::new(),
            due: None,
        }
    }

    #[test]
    fn each_word_is_read_in_any_order_and_the_rest_is_the_title() {
        let today = Date::today();
        let cases = [
            ("Pay rent", task("Pay rent")),
            ("", task("")),
            ("   Pay    rent  ", task("Pay rent")),
            (
                "Pay rent p1 #Home @bills tomorrow",
                QuickTask {
                    priority: Some(1),
                    project: Some("Home".to_owned()),
                    labels: vec!["bills".to_owned()],
                    due: Some(today.plus_days(1)),
                    ..task("Pay rent")
                },
            ),
            (
                "TODAY P4 call @a the @b bank @a",
                QuickTask {
                    priority: Some(4),
                    labels: vec!["a".to_owned(), "b".to_owned()],
                    due: Some(today),
                    ..task("call the bank")
                },
            ),
            (
                "Plan 2030-01-31 p2 p3 #side_project #Work",
                QuickTask {
                    priority: Some(3),
                    project: Some("Work".to_owned()),
                    due: Some("2030-01-31".parse().unwrap()),
                    ..task("Plan")
                },
            ),
            // What only looks like one of them stays in the title
            (
                "p5 p0 # @ todays 2030-1-31 +3 C#",
                task("p5 p0 # @ todays 2030-1-31 +3 C#"),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(parse(text).unwrap(), expected, "{text:?}");
        }
    }

    #[test]
    fn a_date_that_is_no_day_is_refused() {
        for text in ["Pay 2026-02-30", "Pay 2026-13-01", "Pay 0000-00-00"] {
            let error = parse(text).unwrap_err().to_string();
            assert!(
                error.contains("is no day of the calendar"),
                "{text}: {error}"
            );
        }
    }

    #[test]
    fn a_project_is_named_case_spaces_underscores_and_hyphens_aside() {
        for (written, name, same) in [
            ("home", "Home", true),
            ("side_project", "Side project", true),
            ("Side-Project", "side project", true),
            ("side", "Side project", false),
            ("work", "Home", false),
        ] {
            assert_eq!(same_project(written, name), same, "{written} {name}");
        }
    }
}

//! Process rows, agent-process selection, worktree and task derivation, and the rule for a
//! command that reads standard input and gets none. Pure: no file, process or clock.

use std::collections::{BTreeMap, BTreeSet};

/// One process as the operating system reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessRow {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    pub command: String,
    /// Seconds since the process started.
    pub age_secs: u64,
    /// Kernel plus user CPU time so far, in seconds.
    pub cpu_secs: f64,
}

/// A path in comparison form: forward slashes, lower case, no trailing slash.
#[must_use]
pub fn normal_path(text: &str) -> String {
    text.replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

/// The processes that belong to agents: those whose command line names a path under one of
/// `roots`, and every process they started. The oversight process itself, its ancestors and its
/// own children (the helpers it runs to read the system) are never selected.
#[must_use]
pub fn select_agent_rows(rows: &[ProcessRow], roots: &[String], own_pid: u32) -> Vec<ProcessRow> {
    let by_pid: BTreeMap<u32, &ProcessRow> = rows.iter().map(|row| (row.pid, row)).collect();
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for row in rows {
        children.entry(row.parent).or_default().push(row.pid);
    }
    let mut excluded = BTreeSet::from([own_pid]);
    let mut cursor = own_pid;
    while let Some(row) = by_pid.get(&cursor) {
        if row.parent == 0 || row.parent == cursor || !excluded.insert(row.parent) {
            break;
        }
        cursor = row.parent;
    }
    let mut pending = vec![own_pid];
    while let Some(pid) = pending.pop() {
        for child in children.get(&pid).cloned().unwrap_or_default() {
            if excluded.insert(child) {
                pending.push(child);
            }
        }
    }
    let roots: Vec<String> = roots
        .iter()
        .map(|root| normal_path(root))
        .filter(|root| !root.is_empty())
        .collect();
    let mut selected = BTreeSet::new();
    let mut pending = Vec::new();
    for row in rows {
        if excluded.contains(&row.pid) {
            continue;
        }
        let command = row.command.replace('\\', "/").to_ascii_lowercase();
        if roots.iter().any(|root| command.contains(root.as_str())) {
            selected.insert(row.pid);
            pending.push(row.pid);
        }
    }
    while let Some(pid) = pending.pop() {
        for child in children.get(&pid).cloned().unwrap_or_default() {
            if !excluded.contains(&child) && selected.insert(child) {
                pending.push(child);
            }
        }
    }
    let mut out: Vec<ProcessRow> = selected
        .iter()
        .filter_map(|pid| by_pid.get(pid).map(|row| (*row).clone()))
        .collect();
    out.sort_by_key(|row| row.pid);
    out
}

/// The worktree a command line runs in: the first path segment under a root, as
/// `<root>/<segment>` in forward slashes. `None` when no root appears.
#[must_use]
pub fn worktree_of(command: &str, roots: &[String]) -> Option<String> {
    let text = command.replace('\\', "/");
    let lower = text.to_ascii_lowercase();
    for root in roots {
        let root = normal_path(root);
        if root.is_empty() {
            continue;
        }
        let Some(at) = lower.find(&format!("{root}/")) else {
            continue;
        };
        let start = at + root.len() + 1;
        let segment: String = text[start..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '/'))
            .collect();
        if !segment.is_empty() {
            return Some(format!("{}/{segment}", &text[at..at + root.len()]));
        }
    }
    None
}

/// The task a worktree belongs to, when its directory is named `workgraph-wt-<n>`: `WG-<n>`.
/// Other names carry no task, since their key prefix is not known here.
#[must_use]
pub fn task_of(worktree: &str) -> Option<String> {
    let segment = worktree.rsplit('/').next()?;
    let digits = segment.strip_prefix("workgraph-wt-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("WG-{digits}"))
}

/// Commands that read standard input, with how many file operands they take before they stop
/// reading it. `usize::MAX` marks a command that reads standard input whatever its operands.
const STDIN_FILTERS: [(&str, usize); 15] = [
    ("cat", 0),
    ("sort", 0),
    ("head", 0),
    ("tail", 0),
    ("wc", 0),
    ("uniq", 0),
    ("tac", 0),
    ("more", 0),
    ("less", 0),
    ("nl", 0),
    ("cut", 0),
    ("grep", 1),
    ("sed", 1),
    ("awk", 1),
    ("tr", 2),
];

/// The options of each filter whose value is the next word, so that word is not an operand.
fn value_options(program: &str) -> &'static [&'static str] {
    match program {
        "head" | "tail" => &["-n", "-c"],
        "cut" => &["-b", "-c", "-d", "-f"],
        "sort" => &["-k", "-t"],
        "uniq" => &["-f", "-s", "-w"],
        "grep" | "sed" | "awk" | "tr" => &["-e", "-f"],
        _ => &[],
    }
}

/// Whether a command line reads standard input and gets none: a filter with no file operand, no
/// pipe in front of it and no `<` redirection. `cmd /c` and `sh -c` wrappers are looked through
/// once.
#[must_use]
pub fn reads_stdin_without_input(command: &str) -> bool {
    reads_stdin(command, 1)
}

fn reads_stdin(command: &str, wrappers: u8) -> bool {
    if command.contains('|') {
        return false;
    }
    let words = split_words(command);
    let Some(first) = words.first() else {
        return false;
    };
    let program = program_name(first);
    if matches!(program.as_str(), "cmd" | "sh" | "bash" | "zsh") {
        if wrappers == 0 {
            return false;
        }
        let Some(at) = words
            .iter()
            .position(|word| matches!(word.as_str(), "-c" | "/c" | "/C" | "-C"))
        else {
            return false;
        };
        return reads_stdin(&words[at + 1..].join(" "), wrappers - 1);
    }
    if words.iter().any(|word| word.contains('<')) {
        return false;
    }
    if program == "read" {
        return true;
    }
    let Some((_, max_operands)) = STDIN_FILTERS.iter().find(|(name, _)| *name == program) else {
        return false;
    };
    let mut operands = 0usize;
    let mut skip_target = false;
    let mut skip_value = false;
    let takes_value = value_options(&program);
    for word in &words[1..] {
        if skip_target {
            skip_target = false;
        } else if skip_value {
            skip_value = false;
        } else if word == ">" || word == ">>" {
            skip_target = true;
        } else if word.contains('>') {
            continue;
        } else if word.starts_with('-') {
            skip_value = takes_value.contains(&word.as_str());
        } else {
            operands += 1;
        }
    }
    operands <= *max_operands
}

/// The lower-case name of a program, without its directory or `.exe`.
fn program_name(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

/// Splits a command line into words, honouring single and double quotes, which are removed.
fn split_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in command.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            None => word.push(c),
        }
    }
    if started || !word.is_empty() {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, parent: u32, command: &str) -> ProcessRow {
        ProcessRow {
            pid,
            parent,
            name: String::from("x"),
            command: command.to_owned(),
            age_secs: 10,
            cpu_secs: 0.0,
        }
    }

    #[test]
    fn stdin_readers_without_input_are_found() {
        assert!(reads_stdin_without_input("cat > /dev/null"));
        assert!(reads_stdin_without_input("cat"));
        assert!(reads_stdin_without_input("grep foo"));
        assert!(reads_stdin_without_input("sort -n -k 2"));
        assert!(reads_stdin_without_input("cmd /c cat > nul"));
        assert!(reads_stdin_without_input("bash -c 'cat > /dev/null'"));
    }

    #[test]
    fn commands_with_input_are_not_stdin_readers() {
        assert!(!reads_stdin_without_input("cat file.txt"));
        assert!(!reads_stdin_without_input("grep foo file"));
        assert!(!reads_stdin_without_input("cat < input"));
        assert!(!reads_stdin_without_input("ls | cat"));
        assert!(!reads_stdin_without_input(
            "cargo test -p wg-oversight-feature"
        ));
    }

    #[test]
    fn agent_rows_are_selected_with_their_children() {
        let rows = vec![
            row(1, 0, "explorer.exe"),
            row(10, 1, "bash -c cd C:/dev/workgraph-wt-5891 && cargo test"),
            row(
                11,
                10,
                "rustc --crate-name x C:/dev/workgraph-wt-5891/src/lib.rs",
            ),
            row(12, 1, "claude.exe"),
            row(20, 1, "workgraph ps"),
            row(21, 20, "powershell -File C:\\dev\\gpu-lock\\gpu-status.ps1"),
        ];
        let roots = vec![String::from("C:\\dev")];
        let pids: Vec<u32> = select_agent_rows(&rows, &roots, 20)
            .iter()
            .map(|row| row.pid)
            .collect();
        assert_eq!(pids, vec![10, 11]);
    }

    #[test]
    fn worktree_and_task_come_from_the_path() {
        let roots = vec![String::from("C:\\dev")];
        let command = "cmd /c cd C:\\dev\\workgraph-wt-5891\\crates && cargo";
        assert_eq!(
            worktree_of(command, &roots).as_deref(),
            Some("C:/dev/workgraph-wt-5891")
        );
        assert_eq!(
            task_of("C:/dev/workgraph-wt-5891").as_deref(),
            Some("WG-5891")
        );
        assert_eq!(task_of("C:/dev/nyn-verify-checkout"), None);
        assert_eq!(worktree_of("notepad", &roots), None);
    }
}

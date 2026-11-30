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

/// The task number in a name: the longest run of at least three digits (the last one on a tie),
/// as `WG-<n>`. A shorter run such as the `10` of `r10` is not a task number.
#[must_use]
pub fn task_number(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let mut best: Option<&str> = None;
    let mut at = 0;
    while at < bytes.len() {
        if !bytes[at].is_ascii_digit() {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        let run = &name[start..at];
        if run.len() >= 3 && best.is_none_or(|kept| run.len() >= kept.len()) {
            best = Some(run);
        }
    }
    best.map(|digits| format!("WG-{digits}"))
}

/// The task a worktree belongs to, from its directory name: `workgraph-wt-<n>` gives `WG-<n>`,
/// and any other name gives the task number it contains (`nyn-r10-5882` gives `WG-5882`).
#[must_use]
pub fn task_of(worktree: &str) -> Option<String> {
    let segment = worktree.rsplit('/').next()?;
    if let Some(digits) = segment.strip_prefix("workgraph-wt-")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(format!("WG-{digits}"));
    }
    task_number(segment)
}

/// The branch a `HEAD` file names, when it is on a branch: `ref: refs/heads/<name>`.
#[must_use]
pub fn branch_from_head(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("ref: refs/heads/"))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// The task of a GPU-lock entry, from its working directory or else its log path.
#[must_use]
pub fn task_of_paths(paths: &[&str], roots: &[String]) -> Option<String> {
    paths.iter().find_map(|path| {
        // A bare directory has no trailing separator, which `worktree_of` needs to find its segment.
        let worktree = worktree_of(&format!("{path}/"), roots)?;
        task_of(&worktree)
    })
}

/// What attribution can read besides a command line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hints {
    /// The worktree (as [`worktree_of`] gives it) to the branch checked out in it.
    pub branches: BTreeMap<String, String>,
    /// The pid of a GPU-lock entry to the task its working directory or log belongs to.
    pub queue: BTreeMap<u32, String>,
}

/// Whether a process is an agent: the Claude Code process itself, or a shell it started (its
/// command line runs from a Claude Code shell snapshot).
#[must_use]
pub fn is_agent_shell(name: &str, command: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name == "claude.exe" || name == "claude" {
        return true;
    }
    let text = command.replace('\\', "/").to_ascii_lowercase();
    text.contains(".claude/shell-snapshots/") || text.contains("$__claude")
}

/// The directories a shell command changes into, from each `cd <dir>` in it. Quotes and the
/// shell's separators are dropped first, so `cd "C:/dev/x" && make` yields `C:/dev/x`.
#[must_use]
pub fn cd_targets(command: &str) -> Vec<String> {
    let cleaned: String = command
        .chars()
        .map(|c| match c {
            '"' | '\'' | ';' | '&' | '|' | '(' | ')' => ' ',
            other => other,
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    words
        .windows(2)
        .filter(|pair| pair[0] == "cd")
        .map(|pair| pair[1].replace('\\', "/"))
        .collect()
}

/// The task an agent shell works on, from the directories it changes into.
fn agent_shell_task(row: &ProcessRow, roots: &[String]) -> Option<String> {
    if !is_agent_shell(&row.name, &row.command) {
        return None;
    }
    cd_targets(&row.command)
        .iter()
        .find_map(|dir| task_of_paths(&[dir.as_str()], roots))
}

/// The task of every row that has one. A process takes the task of its own GPU-lock entry, else
/// of its worktree (by directory name, then by branch name), else the task of its nearest ancestor
/// that has one, so a `cmd` started under a `gpu-run` inherits that run's task.
#[must_use]
pub fn tasks_by_pid(rows: &[ProcessRow], roots: &[String], hints: &Hints) -> BTreeMap<u32, String> {
    let parents: BTreeMap<u32, u32> = rows.iter().map(|row| (row.pid, row.parent)).collect();
    let direct: BTreeMap<u32, String> = rows
        .iter()
        .filter_map(|row| {
            let task = hints.queue.get(&row.pid).cloned().or_else(|| {
                let from_worktree = worktree_of(&row.command, roots).and_then(|worktree| {
                    task_of(&worktree).or_else(|| {
                        hints
                            .branches
                            .get(&worktree)
                            .and_then(|branch| task_number(branch))
                    })
                });
                from_worktree.or_else(|| agent_shell_task(row, roots))
            })?;
            Some((row.pid, task))
        })
        .collect();
    let mut out = BTreeMap::new();
    for row in rows {
        let mut cursor = row.pid;
        for _ in 0..=rows.len() {
            if let Some(task) = direct.get(&cursor) {
                out.insert(row.pid, task.clone());
                break;
            }
            match parents.get(&cursor) {
                Some(&parent) if parent != 0 && parent != cursor => cursor = parent,
                _ => break,
            }
        }
    }
    out
}

/// Windows system helpers and console hosts: rows that are noise in a process table. They are
/// hidden by default and shown with `--all`.
const SYSTEM_HELPERS: [&str; 12] = [
    "conhost.exe",
    "rundll32.exe",
    "dllhost.exe",
    "sihost.exe",
    "taskhostw.exe",
    "runtimebroker.exe",
    "wmiprvse.exe",
    "backgroundtaskhost.exe",
    "ctfmon.exe",
    "searchprotocolhost.exe",
    "fontdrvhost.exe",
    "svchost.exe",
];

/// Whether a process is a console host or a system helper.
#[must_use]
pub fn is_system_helper(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SYSTEM_HELPERS.contains(&lower.as_str())
}

/// Windows system services that do their work in the background, such as antivirus scanning and
/// the search indexer. They are never agent processes, whatever their command line says.
const SYSTEM_SERVICES: [&str; 7] = [
    "msmpeng.exe",
    "nissrv.exe",
    "mpcmdrun.exe",
    "searchindexer.exe",
    "tiworker.exe",
    "trustedinstaller.exe",
    "services.exe",
];

/// Whether a process is a known Windows system service, by its image name.
#[must_use]
pub fn is_known_system_service(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SYSTEM_SERVICES.contains(&lower.as_str())
}

/// Whether a process is Workgraph's own daemon (`workgraph serve`) or a stdio MCP server
/// (`workgraph mcp`). They are infrastructure, not orphans, whatever CPU they use.
#[must_use]
pub fn is_workgraph_infrastructure(name: &str, command: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower != "workgraph.exe" && lower != "workgraph" {
        return false;
    }
    command
        .split_whitespace()
        .nth(1)
        .is_some_and(|sub| sub == "serve" || sub == "mcp")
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

    #[test]
    fn a_task_number_comes_from_the_directory_name() {
        assert_eq!(task_of("C:/dev/nyn-r10-5882").as_deref(), Some("WG-5882"));
        assert_eq!(task_of("C:/dev/nyn-k-5858o").as_deref(), Some("WG-5858"));
        assert_eq!(task_of("C:/dev/nyn-r10"), None);
        assert_eq!(task_number("nyn-verify-checkout"), None);
    }

    #[test]
    fn a_task_number_comes_from_the_branch_name() {
        assert_eq!(
            task_number("wg-5894-ps-attribution").as_deref(),
            Some("WG-5894")
        );
        assert_eq!(
            branch_from_head("ref: refs/heads/wg-5894-ps-attribution\n").as_deref(),
            Some("wg-5894-ps-attribution")
        );
        assert_eq!(branch_from_head("0123abcd\n"), None);
    }

    #[test]
    fn a_process_inherits_the_task_of_its_ancestor() {
        let roots = vec![String::from("C:\\dev")];
        let rows = vec![
            // The GPU-lock holder: its queue entry names the task through its working directory.
            row(30, 1, "pwsh -File C:\\dev\\gpu-lock\\gpu-run.ps1"),
            // A render under the holder has no task in its own command line.
            row(31, 30, "cmd /c nemora_render --frames 3"),
            row(32, 31, "nemora_render.exe --out C:\\tmp\\frames"),
            // An unrelated process with no task anywhere up its chain.
            row(40, 1, "cmd /c cargo test"),
        ];
        let hints = Hints {
            branches: BTreeMap::new(),
            queue: BTreeMap::from([(30, String::from("WG-5882"))]),
        };
        let tasks = tasks_by_pid(&rows, &roots, &hints);
        assert_eq!(tasks.get(&31).map(String::as_str), Some("WG-5882"));
        assert_eq!(tasks.get(&32).map(String::as_str), Some("WG-5882"));
        assert_eq!(tasks.get(&40), None);
    }

    #[test]
    fn a_worktree_branch_and_a_queue_path_give_a_task() {
        let roots = vec![String::from("C:\\dev")];
        let rows = vec![
            row(50, 1, "bash -c cd C:/dev/nyn-scratch && make"),
            row(51, 1, "bash -c cd C:/dev/nyn-scratch && make"),
        ];
        let hints = Hints {
            branches: BTreeMap::from([(
                String::from("C:/dev/nyn-scratch"),
                String::from("wg-5858-k"),
            )]),
            queue: BTreeMap::new(),
        };
        let tasks = tasks_by_pid(&rows, &roots, &hints);
        assert_eq!(tasks.get(&50).map(String::as_str), Some("WG-5858"));
        assert_eq!(
            task_of_paths(&["C:\\dev\\nyn-r10-5882", "C:\\tmp\\a.log"], &roots).as_deref(),
            Some("WG-5882")
        );
        assert_eq!(task_of_paths(&["C:\\tmp\\a.log"], &roots), None);
    }

    #[test]
    fn console_hosts_and_system_helpers_are_recognised() {
        assert!(is_system_helper("conhost.exe"));
        assert!(is_system_helper("RUNDLL32.EXE"));
        assert!(!is_system_helper("nemora_render.exe"));
    }

    #[test]
    fn agent_shells_are_recognised_by_their_snapshot_or_name() {
        assert!(is_agent_shell(
            "bash.exe",
            "bash.exe -c \"source /c/Users/Brice/.claude/shell-snapshots/snapshot-bash-1.sh\""
        ));
        assert!(is_agent_shell("bash.exe", "bash -c eval \"$__claude_x\""));
        assert!(is_agent_shell("claude.exe", "claude.exe"));
        assert!(!is_agent_shell(
            "python.exe",
            "C:\\python\\python.exe -I gate.py"
        ));
    }

    #[test]
    fn a_shell_cd_target_gives_the_task_of_its_children() {
        assert_eq!(
            cd_targets("bash.exe -c \"cd C:/dev/nyn-k-stack5858 && make\""),
            vec![String::from("C:/dev/nyn-k-stack5858")]
        );
        // A relative command line carries no worktree; the agent shell's `cd` supplies it.
        let roots = vec![String::from("C:\\dev")];
        let rows = [
            ProcessRow {
                pid: 100,
                parent: 1,
                name: String::from("bash.exe"),
                command: String::from(
                    "bash.exe -c \"cd C:/dev/nyn-k-stack5858 && source /c/Users/Brice/.claude/shell-snapshots/s.sh\"",
                ),
                age_secs: 500,
                cpu_secs: 0.0,
            },
            ProcessRow {
                pid: 27008,
                parent: 100,
                name: String::from("python.exe"),
                command: String::from(
                    "C:\\python\\python.exe -I tools/nemora_kernels/gate.py probe out/stack/k1/pa",
                ),
                age_secs: 400,
                cpu_secs: 0.0,
            },
        ];
        let tasks = tasks_by_pid(&rows, &roots, &Hints::default());
        assert_eq!(tasks.get(&27008).map(String::as_str), Some("WG-5858"));
        assert_eq!(tasks.get(&100).map(String::as_str), Some("WG-5858"));
    }
}

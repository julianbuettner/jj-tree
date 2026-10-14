//! Thin wrapper around the `jj` binary. jj has no stable library API, so we
//! shell out and parse machine-friendly template output.

use std::process::{Command, Output};

use anyhow::{Context, Result, bail};

/// Which diff to show, mirroring the selectors of `jj diff`.
#[derive(Debug, Clone)]
pub struct DiffSpec {
    pub revisions: Vec<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub filesets: Vec<String>,
    pub git: bool,
}

impl DiffSpec {
    fn selector_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.from.is_none() && self.to.is_none() {
            if self.revisions.is_empty() {
                args.extend(["-r".into(), "@".into()]);
            }
            for rev in &self.revisions {
                args.extend(["-r".into(), rev.clone()]);
            }
        }
        if let Some(from) = &self.from {
            args.extend(["--from".into(), from.clone()]);
        }
        if let Some(to) = &self.to {
            args.extend(["--to".into(), to.clone()]);
        }
        args
    }

    /// Restricts `node` (a fileset expression) to the user-provided filesets.
    fn restrict(&self, node: Option<String>) -> Option<String> {
        let user = (!self.filesets.is_empty()).then(|| {
            let parts: Vec<String> = self.filesets.iter().map(|f| format!("({f})")).collect();
            parts.join(" | ")
        });
        match (user, node) {
            (Some(user), Some(node)) => Some(format!("({user}) & ({node})")),
            (user, node) => user.or(node),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Modified,
    Added,
    Removed,
    Renamed,
    Copied,
}

impl Status {
    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "M" => Self::Modified,
            "A" => Self::Added,
            "D" => Self::Removed,
            "R" => Self::Renamed,
            "C" => Self::Copied,
            other => bail!("unknown diff status {other:?}"),
        })
    }

    pub fn char(self) -> char {
        match self {
            Self::Modified => 'M',
            Self::Added => 'A',
            Self::Removed => 'D',
            Self::Renamed => 'R',
            Self::Copied => 'C',
        }
    }
}

/// One entry of the diff. Paths are relative to the workspace root and use `/`.
#[derive(Debug, Clone)]
pub struct FileChange {
    pub status: Status,
    pub source: String,
    pub target: String,
}

fn jj() -> Command {
    let mut cmd = Command::new("jj");
    cmd.args(["--no-pager"]);
    cmd
}

fn check(output: Output, what: &str) -> Result<Vec<u8>> {
    if !output.status.success() {
        // jj's stderr already reads like "Error: ...", plus hints.
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.trim().is_empty() {
            bail!("{what} failed with {}", output.status);
        }
        bail!("{}", stderr.trim());
    }
    Ok(output.stdout)
}

/// Lists changed files. This snapshots the working copy; every later call uses
/// `--ignore-working-copy` so all views show the same state.
pub fn changed_files(spec: &DiffSpec) -> Result<Vec<FileChange>> {
    let mut cmd = jj();
    cmd.args(["--color", "never", "diff"])
        .args(spec.selector_args())
        .args([
            "-T",
            r#"status_char ++ "\0" ++ source.path() ++ "\0" ++ target.path() ++ "\0""#,
        ]);
    if let Some(fileset) = spec.restrict(None) {
        cmd.arg("--").arg(fileset);
    }
    let output = cmd.output().context("failed to run jj")?;
    let stdout = String::from_utf8(check(output, "jj diff")?).context("non UTF-8 path")?;

    let fields: Vec<&str> = stdout.split_terminator('\0').collect();
    fields
        .chunks(3)
        .map(|chunk| {
            let [status, source, target] = chunk else {
                bail!("unexpected jj diff output");
            };
            Ok(FileChange {
                status: Status::parse(status)?,
                source: source.to_string(),
                target: target.to_string(),
            })
        })
        .collect()
}

/// One colored line per commit describing what is diffed, in jj's own style.
pub fn header(spec: &DiffSpec) -> Vec<(String, Vec<u8>)> {
    let log = |revset: &str| -> Vec<u8> {
        jj().args([
            "--ignore-working-copy",
            "--color",
            "always",
            "log",
            "--no-graph",
        ])
        .args(["-T", "builtin_log_oneline", "-r", revset])
        .output()
        .ok()
        .and_then(|o| check(o, "jj log").ok())
        .unwrap_or_else(|| revset.as_bytes().to_vec())
    };
    if spec.from.is_some() || spec.to.is_some() {
        let from = spec.from.as_deref().unwrap_or("@");
        let to = spec.to.as_deref().unwrap_or("@");
        vec![("from ".into(), log(from)), ("to   ".into(), log(to))]
    } else {
        let revset = if spec.revisions.is_empty() {
            "@".to_string()
        } else {
            spec.revisions.join(" | ")
        };
        vec![(String::new(), log(&revset))]
    }
}

/// Quotes a path as a fileset string literal.
fn quote(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    out.push('"');
    for c in path.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What part of the diff to render.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Scope {
    All,
    Dir(String),
    File { source: String, target: String },
}

impl Scope {
    fn fileset(&self) -> Option<String> {
        match self {
            Self::All => None,
            Self::Dir(dir) => Some(format!("root:{}", quote(dir))),
            Self::File { source, target } if source == target => {
                Some(format!("root-file:{}", quote(target)))
            }
            Self::File { source, target } => Some(format!(
                "root-file:{} | root-file:{}",
                quote(source),
                quote(target)
            )),
        }
    }
}

/// Renders the diff for `scope` with the user's configured diff format.
pub fn diff(spec: &DiffSpec, scope: &Scope, width: u16) -> Result<Vec<u8>> {
    let mut cmd = jj();
    cmd.args(["--ignore-working-copy", "--color", "always", "diff"])
        .args(spec.selector_args())
        .env("COLUMNS", width.to_string());
    if spec.git {
        cmd.arg("--git");
    }
    if let Some(fileset) = spec.restrict(scope.fileset()) {
        cmd.arg("--").arg(fileset);
    }
    check(cmd.output().context("failed to run jj")?, "jj diff")
}

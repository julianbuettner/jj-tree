//! File tree built from the changed paths, with collapsible directories.
//! Like lazygit, chains of directories with a single child directory are
//! compressed into one node (`src/foo/bar`).

use std::collections::{BTreeMap, HashSet};

use crate::jj::{FileChange, Scope};

#[derive(Debug)]
pub enum NodeKind {
    Dir {
        children: Vec<usize>,
        expanded: bool,
    },
    File(FileChange),
}

#[derive(Debug)]
pub struct Node {
    /// Text shown in the tree (possibly several compressed path components).
    pub name: String,
    /// Workspace-relative path; empty for the root.
    pub path: String,
    pub depth: usize,
    pub parent: Option<usize>,
    pub kind: NodeKind,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, NodeKind::Dir { .. })
    }

    pub fn scope(&self) -> Scope {
        match &self.kind {
            NodeKind::Dir { .. } if self.path.is_empty() => Scope::All,
            NodeKind::Dir { .. } => Scope::Dir(self.path.clone()),
            NodeKind::File(change) => Scope::File {
                source: change.source.clone(),
                target: change.target.clone(),
            },
        }
    }
}

#[derive(Default)]
struct Builder {
    dirs: BTreeMap<String, Builder>,
    files: Vec<FileChange>,
}

pub struct Tree {
    /// `nodes[0]` is the root directory.
    pub nodes: Vec<Node>,
}

pub const ROOT: usize = 0;

impl Tree {
    pub fn new(changes: Vec<FileChange>) -> Self {
        let mut root = Builder::default();
        for change in changes {
            let mut dir = &mut root;
            let mut components: Vec<&str> = change.target.split('/').collect();
            components.pop();
            for component in components {
                dir = dir.dirs.entry(component.to_string()).or_default();
            }
            dir.files.push(change);
        }
        let mut tree = Tree { nodes: Vec::new() };
        tree.add_dir("/".into(), String::new(), 0, None, root);
        tree
    }

    fn add_dir(
        &mut self,
        mut name: String,
        mut path: String,
        depth: usize,
        parent: Option<usize>,
        mut builder: Builder,
    ) -> usize {
        while parent.is_some() && builder.files.is_empty() && builder.dirs.len() == 1 {
            let (child_name, child) = builder.dirs.pop_first().unwrap();
            name = format!("{name}/{child_name}");
            path = format!("{path}/{child_name}");
            builder = child;
        }

        let idx = self.nodes.len();
        self.nodes.push(Node {
            name,
            path: path.clone(),
            depth,
            parent,
            kind: NodeKind::Dir {
                children: Vec::new(),
                expanded: true,
            },
        });

        let mut children = Vec::new();
        for (child_name, child) in builder.dirs {
            let child_path = if path.is_empty() {
                child_name.clone()
            } else {
                format!("{path}/{child_name}")
            };
            children.push(self.add_dir(child_name, child_path, depth + 1, Some(idx), child));
        }
        builder.files.sort_by(|a, b| a.target.cmp(&b.target));
        for change in builder.files {
            children.push(self.nodes.len());
            self.nodes.push(Node {
                name: file_label(&change),
                path: change.target.clone(),
                depth: depth + 1,
                parent: Some(idx),
                kind: NodeKind::File(change),
            });
        }

        if let NodeKind::Dir { children: c, .. } = &mut self.nodes[idx].kind {
            *c = children;
        }
        idx
    }

    /// Node indices in display order, skipping children of collapsed dirs.
    pub fn visible(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut stack = vec![ROOT];
        while let Some(idx) = stack.pop() {
            rows.push(idx);
            if let NodeKind::Dir {
                children,
                expanded: true,
            } = &self.nodes[idx].kind
            {
                stack.extend(children.iter().rev());
            }
        }
        rows
    }

    pub fn file_count(&self) -> usize {
        self.nodes.iter().filter(|n| !n.is_dir()).count()
    }

    pub fn is_expanded(&self, idx: usize) -> bool {
        matches!(self.nodes[idx].kind, NodeKind::Dir { expanded: true, .. })
    }

    pub fn first_child(&self, idx: usize) -> Option<usize> {
        match &self.nodes[idx].kind {
            NodeKind::Dir { children, .. } => children.first().copied(),
            NodeKind::File(_) => None,
        }
    }

    pub fn set_expanded(&mut self, idx: usize, value: bool) {
        if let NodeKind::Dir { expanded, .. } = &mut self.nodes[idx].kind {
            *expanded = value;
        }
    }

    /// Expands or collapses every directory except the root.
    pub fn set_all_expanded(&mut self, value: bool) {
        for idx in 1..self.nodes.len() {
            self.set_expanded(idx, value);
        }
    }

    pub fn collapsed_paths(&self) -> HashSet<String> {
        self.nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.kind,
                    NodeKind::Dir {
                        expanded: false,
                        ..
                    }
                )
            })
            .map(|n| n.path.clone())
            .collect()
    }

    pub fn collapse_paths(&mut self, paths: &HashSet<String>) {
        for idx in 0..self.nodes.len() {
            if paths.contains(&self.nodes[idx].path) {
                self.set_expanded(idx, false);
            }
        }
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.path == path)
    }
}

fn file_label(change: &FileChange) -> String {
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let target = base(&change.target);
    if change.source == change.target {
        return target;
    }
    let dir = |p: &str| p.rsplit_once('/').map(|(d, _)| d.to_string());
    let source = if dir(&change.source) == dir(&change.target) {
        base(&change.source)
    } else {
        change.source.clone()
    };
    format!("{source} → {target}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jj::Status;

    fn change(status: Status, source: &str, target: &str) -> FileChange {
        FileChange {
            status,
            source: source.into(),
            target: target.into(),
        }
    }

    fn render(tree: &Tree) -> Vec<String> {
        tree.visible()
            .into_iter()
            .map(|i| format!("{}{}", "  ".repeat(tree.nodes[i].depth), tree.nodes[i].name))
            .collect()
    }

    #[test]
    fn builds_compressed_tree_with_dirs_first() {
        let tree = Tree::new(vec![
            change(Status::Modified, "a/b/x.txt", "a/b/x.txt"),
            change(Status::Added, "top.txt", "top.txt"),
            change(Status::Renamed, "c/y.txt", "c/z.txt"),
            change(Status::Renamed, "old/q.txt", "c/q.txt"),
        ]);
        assert_eq!(
            render(&tree),
            [
                "/",
                "  a/b",
                "    x.txt",
                "  c",
                "    old/q.txt → q.txt",
                "    y.txt → z.txt",
                "  top.txt",
            ]
        );
        assert_eq!(
            tree.nodes[tree.find("a/b").unwrap()].scope(),
            Scope::Dir("a/b".into())
        );
        assert_eq!(tree.nodes[ROOT].scope(), Scope::All);
    }

    #[test]
    fn collapsed_dirs_hide_children() {
        let mut tree = Tree::new(vec![
            change(Status::Modified, "a/x", "a/x"),
            change(Status::Modified, "b/y", "b/y"),
        ]);
        let a = tree.find("a").unwrap();
        tree.set_expanded(a, false);
        assert_eq!(render(&tree), ["/", "  a", "  b", "    y"]);
    }
}

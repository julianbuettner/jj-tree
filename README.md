# jjt — jj diff tree

I missed a lazygit like tree based preview for jj changes, so I let Claude implement one.

> [!WARNING]
> This project is vibe-coded: it was written completely by an LLM, and the code hasn't had a human review.
> I tested it and it appears to work, but still.

A terminal UI for browsing the changes of a [Jujutsu (jj)](https://github.com/jj-vcs/jj) revision as a file tree, with the diff next to it. Select a file to see its diff, or a directory to see the diff of everything below it.

## Install

You need [`jj`](https://jj-vcs.github.io/jj/latest/install-and-setup/) on your `PATH` (tested with jj 0.45) and Rust 1.88 or newer.

```sh
cargo install --locked --git https://github.com/julianbuettner/jj-tree
```

This installs the `jjt` binary.

## Usage

Run it inside a jj repository. The arguments work like the ones of `jj diff`:

```sh
jjt                     # changes in the working-copy commit (@)
jjt -r @-               # changes in another revision
jjt --from main --to @  # changes between two revisions
jjt src/ docs/          # only these paths
jjt --git               # Git-format diffs
```

jj renders the diffs itself, so your diff format and color settings apply.

## Keys

The keys are vim-style, and the footer lists the most common ones. You can also click and scroll with the mouse.

| Key | Action |
| --- | --- |
| `j` `k` / arrows | Move in the tree, scroll in the diff |
| `h` `l` | Collapse or expand a directory, scroll an unwrapped diff sideways |
| `Enter` / `Space` | Toggle a directory, open a file's diff |
| `Tab` | Switch between tree and diff |
| `za` `zR` `zM` | Toggle a fold, open all, close all |
| `gg` `G` | Jump to top or bottom |
| `Ctrl-d` `Ctrl-u` | Move half a page |
| `w` | Turn wrapping of long diff lines off or on |
| `r` | Refresh |
| `q` | Quit |

## Read-only

jjt doesn't change your repository. It only runs `jj diff` and `jj log`. Like every jj command, those snapshot the working copy, which happens when jjt starts and when you press `r`.

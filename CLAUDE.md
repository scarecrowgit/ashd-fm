# Rules for agents in this repository

Several agents, on two machines, may work on this repository at the same time. These rules
keep them out of each other's way and keep work from being lost. How to split the
code between them: ARCHITECTURE.md, "Rules for parallel work".

- The main checkout stays on `main` and clean. Do not edit files, switch branches or commit
  there.
- One task = one worktree + one branch, started from a fresh `origin/main`. The app is the same
  on every machine, so the branch is just `<task>`:

  ```sh
  git fetch origin
  git worktree add <worktrees>/<task>/ashd-fm -b <task> origin/main
  ```

  `<worktrees>` is `~/worktrees` on the laptop and `/mnt/storage/worktrees` on the desktop.
- Commit after every finished step and push your own branch; never end a turn with uncommitted
  changes. Unfinished work is a `wip: ...` commit on your branch.
- Changes you did not make belong to another session or to the user: do not commit, stash,
  restore or delete them.
- Files move between the machines only through git, never by copying over a checkout.
- Into `main` only when the user has asked for it, one branch at a time:
  1. `git fetch origin && git rebase origin/main`
  2. `nix-shell --run 'cargo test'`
  3. `git push origin HEAD:main`, never with force. Rejected means someone was first: start
     again from 1.
  4. `git pull --ff-only` in the main checkouts, then remove the worktree and the branch.
- The system picks the new version up through the `fm-src` input of the NixOS configuration:
  bump it there (`nix flake update fm-src`) as a task of its own, after the merge here.

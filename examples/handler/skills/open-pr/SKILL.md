---
name: open-pr
description: How to change code in one of the owner's repos and open a draft pull request, and how to handle its reviews and failing checks. Use when a task's next step is a code change.
---

# Open a pull request

Pull requests are opened with the owner's account, so they're drafts. Marking one ready, asking for
reviewers, commenting and merging stay the owner's.

1. Get the code: `git clone --filter=blob:none https://github.com/OWNER/REPO /workspace/REPO`.
2. Read the repo's rules first: `AGENTS.md`, `CONTRIBUTING.md`, and how it lints and tests. They win
   over anything here.
3. `git switch -c <what-it-does>`, a few lowercase words joined by hyphens.
4. Make the change, and only that. Match the code around it.
5. Run the repo's lint, and the tests nearest the change. Read the whole diff as its reviewer would.
6. Commit in the repo's style, as the owner: take `user.name` and `user.email` for `git config` from
   `gh api user`, with the address `<id>+<login>@users.noreply.github.com`.
7. Push the branch, then `gh pr create --draft` with a short description: why, what changed, and what
   you tested. Leave out Slack and the task.
8. Put it on the task: `task link` it, `task watch` it for
   `reviewed,commented,checks_completed,merged,closed`, and set the task to `waiting`.

When the watch fires, look before you act. A review's findings are in
`gh api repos/OWNER/REPO/pulls/N/comments`, and a failing check's output in
`gh run view RUN --log-failed`. Fix what's real, and push to the same branch.

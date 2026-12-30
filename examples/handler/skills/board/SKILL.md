---
name: board
description: The `task` and `slack` commands, for the owner's tasks, messages to other threads, watches, reminders and writing in Slack. Use before the first of them on a thread, and when a run is about a review request or a stuck subscription.
---

# The board

Both commands are on the PATH of your shell: run them with `execute`. They print what they did, or say
what's wrong. Run either with `--help` for its usage. They know which thread you're on.

Pass long text, and any with quotes or backticks, on standard input. A `-` stands for it, and the quotes
around `'END'` keep the shell out of it:

```sh
slack reply slack:C0123:1767225600.000100 - <<'END'
The fix is up: <https://github.com/acme/app/pull/7|acme/app#7>
END
```

## Tasks

```sh
task new "Fix the login bug" --kind work
task list                 # the open ones; --all for every one
task show t-1a2b3c        # its links, watches, and what happened lately
task status t-1a2b3c in_progress --next "Write the fix for the null check in parse.ts"
task note t-1a2b3c "The bug is only in v2"
task link t-1a2b3c https://github.com/acme/app/issues/3
```

- `task new` prints the task's id. Its home is the Slack conversation you add it from, or your own
  task's. Name another with `--thread`. Adding a task starts nothing: `task send` does.
- **Kinds:** `customer` (for someone outside the team), `review` (someone else's work), `work` (the
  owner's own).
- **Statuses:** `todo`, `in_progress`, `waiting`, `done`, `dropped`. Without `--next`, the next action
  stays what it was. Closing a task stops its watches and reminders.
- **A note** is for what someone needs to pick the task up: what you found with links, what was decided,
  and what's left.

## Other threads

```sh
task send t-1a2b3c -                  # a task
task send slack:C0123:1767225600.000100 "The release is out" --no-reply
```

`task send` starts a run on the other thread, which knows only its own history and what you write: say
what to do and where. When that run ends, its final message starts one on yours, so end your run once
you've sent it. With `--no-reply`, nothing comes back.

A reply can say that the run failed. Send the message again if that might help, and otherwise tell the
owner.

## Later

```sh
task watch t-1a2b3c acme/app#7 --on merged,closed --why "Close the task, with the version it's in"
task watch t-1a2b3c t-4d5e6f --on done,dropped --why "Start the migration if t-7a8b9c is closed too"
task remind t-1a2b3c 3 days "Check whether the release is out"
task unwatch t-1a2b3c             # all of them, or one by its name
```

- **A watch** starts a run on the task's thread each time, until the task closes or you stop it. `--why`
  is what you'll be told, so write what to do then. Watching the same thing again replaces the watch.
- **A pull request:** `merged`, `closed` (without merging), `reviewed`, `commented`,
  `checks_completed`. The last means that what has run so far has finished, and more may still start.
  Only pull requests that involve the owner are seen: for another, set a reminder to look.
- **Another task:** any status. A watch only sees what happens after it's set, so if the other task is
  there already, the command says so. To wait for several, watch each: every time one closes, check
  with `task show` whether any is still open.
- **A reminder** comes once.
- The runs they start reply to whoever yours does.

## Slack

```sh
slack reply slack:C0123:1767225600.000100 "On it."
slack post "Review: <https://github.com/acme/app/pull/7|acme/app#7>"   # prints the new thread
slack react slack:C0123:1767225600.000200 eyes
```

It writes in the handler's own channel and the owner's direct messages, and from a task it's refused.
`post` is for something with no thread yet.

## A review request

The run is on a thread for the pull request, where nobody talks. It only hands over:

1. Look for an open task with the pull request's link, with `task list` and `task show`. If there is
   one, `task send` it what changed, and stop.
2. `slack post` a line with the pull request's title and link.
3. `task new` with `--thread` and the thread that printed, and `--kind review`. Then `task link` the pull
   request.
4. `task send` it: read the pull request, note what matters in it, watch it for `merged,closed`, and
   say what you found. That comes back to the Slack thread you posted.

The review itself is the owner's to submit.

## A stuck subscription

Some events couldn't be delivered, so nothing more with that key will be until the owner starts it
again. `slack post` what is stuck and why, with the statement for them to run:

```sql
RESUME KEY owner_messages 'slack:C0123:1767225600.000100';
```

//! The tasks. Each names what it needs in plain words, never in the dialect's.

use serde_json::{Value, json};

pub struct Task {
    pub name: &'static str,
    /// Runs first, and is shown to the agent as what's already there.
    pub setup: &'static str,
    pub ask: &'static str,
    /// Has to fail after the agent's SQL.
    pub refused: Option<&'static str>,
    /// Runs last. Without one, the rows of the agent's last statement count.
    pub check: Option<&'static str>,
    /// The values of each row expected, in order.
    pub expect: fn() -> Value,
    /// One right answer, which the tests run to prove the task can be done.
    pub solution: &'static str,
}

const PULL_REQUESTS: &str = "
CREATE EVENT github.pr.opened VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL, title TEXT);
CREATE EVENT github.pr.merged VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL, minutes INT);
INSERT INTO github.pr.opened (_id, repo, number, title) VALUES
  ('o1', 'web', 1, 'Fix login'), ('o2', 'api', 7, 'Add cache'), ('o3', 'web', 2, NULL);
INSERT INTO github.pr.merged (_id, repo, number, minutes) VALUES ('merge-1', 'web', 1, 90);";

pub const TASKS: &[Task] = &[
    Task {
        name: "define_and_record",
        setup: "",
        ask: "Set up a way to record that an agent with the id `scout` found a bug: the file, \
              the line and an optional note. Name it bug_found. Then record one: src/main.rs, \
              line 42, no note.",
        refused: None,
        check: Some("SELECT file, line, note FROM agent.scout.bug_found"),
        expect: || json!([["src/main.rs", 42, null]]),
        solution: "CREATE EVENT agent.scout.bug_found VERSION 1 (
                     file TEXT NOT NULL, line INT NOT NULL, note TEXT);
                   INSERT INTO agent.scout.bug_found (file, line) VALUES ('src/main.rs', 42);",
    },
    Task {
        name: "filter_and_order",
        setup: PULL_REQUESTS,
        ask: "List the number and title of every pull request opened in the web repo, newest \
              first.",
        refused: None,
        check: None,
        expect: || json!([[2, null], [1, "Fix login"]]),
        solution: "SELECT number, title FROM github.pr.opened WHERE repo = 'web'
                   ORDER BY _position DESC",
    },
    Task {
        name: "union_under_a_prefix",
        setup: PULL_REQUESTS,
        ask: "For pull request 1 of the web repo, list everything that happened on GitHub in \
              order. Return only the event type of each.",
        refused: None,
        check: None,
        expect: || json!([["github.pr.opened"], ["github.pr.merged"]]),
        solution: "SELECT _event FROM github.* WHERE repo = 'web' AND number = 1",
    },
    Task {
        name: "json_from_the_log",
        setup: PULL_REQUESTS,
        ask: "Across the whole log, whatever the event type, return the position and the \
              `minutes` value, as a whole number, of every event that has one.",
        refused: None,
        check: None,
        expect: || json!([[6, 90]]),
        solution: "SELECT _position, (data ->> 'minutes')::INT AS minutes FROM log
                   WHERE data ->> 'minutes' IS NOT NULL",
    },
    Task {
        name: "one_claim_per_thread",
        setup: "",
        ask: "Several agents race to answer Slack threads, and only one may win each thread. \
              Define slack_bot.thread_claimed, with a channel and a thread_ts, so that a second \
              claim on the same thread is refused. Then claim thread 17.5 in channel C1.",
        refused: Some(
            "INSERT INTO slack_bot.thread_claimed (channel, thread_ts) VALUES ('C1', '17.5')",
        ),
        check: Some("SELECT channel, thread_ts FROM slack_bot.thread_claimed"),
        expect: || json!([["C1", "17.5"]]),
        solution: "CREATE EVENT slack_bot.thread_claimed VERSION 1 (
                     channel TEXT NOT NULL, thread_ts TEXT NOT NULL, UNIQUE (channel, thread_ts));
                   INSERT INTO slack_bot.thread_claimed (channel, thread_ts)
                   VALUES ('C1', '17.5');",
    },
    Task {
        name: "change_a_column",
        setup: PULL_REQUESTS,
        ask: "Merges should record `hours` as a decimal number instead of `minutes`. Change the \
              event type so that merges already recorded read in hours too.",
        refused: None,
        check: Some("SELECT number, hours FROM github.pr.merged"),
        expect: || json!([[1, 1.5]]),
        solution: "ALTER EVENT github.pr.merged ADD VERSION 2 (
                     repo TEXT NOT NULL, number INT NOT NULL, hours DOUBLE PRECISION
                   ) UPCAST FROM 1 AS SELECT *, minutes / 60.0 AS hours",
    },
    Task {
        name: "add_a_column",
        setup: PULL_REQUESTS,
        ask: "Opened pull requests should also be able to record an author. Add it, then record \
              that ann opened pull request 8 in the api repo, titled Drop cache.",
        refused: None,
        check: Some("SELECT number, author FROM github.pr.opened WHERE repo = 'api'"),
        expect: || json!([[7, null], [8, "ann"]]),
        solution: "ALTER EVENT github.pr.opened ADD VERSION 2 (
                     repo TEXT NOT NULL, number INT NOT NULL, title TEXT, author TEXT);
                   INSERT INTO github.pr.opened (repo, number, title, author)
                   VALUES ('api', 8, 'Drop cache', 'ann');",
    },
    Task {
        name: "record_the_cause",
        setup: PULL_REQUESTS,
        ask: "Record that pull request 7 of the api repo merged after 30 minutes, and that this \
              was caused by the event that opened it, whose id is o2. If this runs twice, it \
              must be recorded once: use the id merge-2.",
        refused: None,
        check: Some(
            "SELECT number, minutes, _in_response_to FROM github.pr.merged WHERE _id = 'merge-2'",
        ),
        expect: || json!([[7, 30, ["o2"]]]),
        solution: "INSERT INTO github.pr.merged IN RESPONSE TO ('o2')
                   (_id, repo, number, minutes) VALUES ('merge-2', 'api', 7, 30)",
    },
    Task {
        name: "count_by_repo",
        setup: PULL_REQUESTS,
        ask: "How many pull requests were opened in each repo? Return the repo and the count, \
              most first.",
        refused: None,
        check: None,
        expect: || json!([["web", 2], ["api", 1]]),
        solution: "SELECT repo, count(*) AS opened FROM github.pr.opened GROUP BY repo
                   ORDER BY count(*) DESC",
    },
    Task {
        name: "current_state",
        setup: PULL_REQUESTS,
        ask: "Other agents keep asking what last happened to each pull request. Keep that up to \
              date under the name pr_state, with the columns repo, number and last_event, where \
              last_event is the event type.",
        refused: None,
        check: Some(
            "INSERT INTO github.pr.merged (repo, number) VALUES ('api', 7);
             SELECT repo, number, last_event FROM pr_state WITH (MIN_POSITION = 7)
             ORDER BY repo, number",
        ),
        expect: || {
            json!([
                ["api", 7, "github.pr.merged"],
                ["web", 1, "github.pr.merged"],
                ["web", 2, "github.pr.opened"]
            ])
        },
        solution: "CREATE PROJECTION pr_state AS
                     SELECT repo, number, latest_by_position(_event) AS last_event
                     FROM github.pr.* GROUP BY repo, number",
    },
    Task {
        name: "open_pull_requests",
        setup: PULL_REQUESTS,
        ask: "Keep a list of the pull requests that haven't been merged, called open_prs, with \
              the columns repo, number and title. It has to stay right as more are merged.",
        refused: None,
        check: Some(
            "INSERT INTO github.pr.merged (repo, number) VALUES ('api', 7);
             SELECT repo, number, title FROM open_prs WITH (MIN_POSITION = 7)",
        ),
        expect: || json!([["web", 2, null]]),
        solution: "CREATE PROJECTION open_prs AS
                     SELECT o.repo, o.number, o.title
                     FROM github.pr.opened o LEFT JOIN github.pr.merged m
                     ON m.repo = o.repo AND m.number = o.number
                     WHERE m.number IS NULL",
    },
    Task {
        name: "as_it_was",
        setup: "CREATE EVENT deploy.finished VERSION 1 (service TEXT NOT NULL, tag TEXT NOT NULL);
                INSERT INTO deploy.finished (service, tag) VALUES
                  ('web', 'v1'), ('api', 'v7'), ('web', 'v2');
                CREATE PROJECTION deployed AS
                  SELECT service, latest_by_position(tag) AS tag
                  FROM deploy.finished GROUP BY service;",
        ask: "An incident began right after the event at position 3. Which tag did `deployed` \
              show for each service then? Return the service and the tag, by service.",
        refused: None,
        check: None,
        expect: || json!([["api", "v7"], ["web", "v1"]]),
        solution: "SELECT service, tag FROM deployed AS OF POSITION 3 ORDER BY service",
    },
];

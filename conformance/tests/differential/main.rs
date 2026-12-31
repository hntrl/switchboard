//! Runs generated statements on the store and on the reference interpreter, and checks that
//! they agree. A failure prints its seed; `cargo xtask repro <seed>` runs it again.

mod generate;

use generate::Generator;
use serde_json::{Map, Value};
use switchboard_conformance::fresh_store;
use switchboard_dialect::ast::{DeliverTo, Run, Statement};
use switchboard_dialect::parse;
use switchboard_reference::{self as reference, GENERATED, Log, json_equal};
use switchboard_store::{Error, Offers, Outcome, Store};

const SEED: &str = "SWITCHBOARD_SEED";
/// Runs this many new seeds instead of the fixed ones.
const CASES: &str = "SWITCHBOARD_CASES";
const STATEMENTS: usize = 80;

#[tokio::test]
async fn the_store_agrees_with_the_reference() {
    let number = |name| {
        std::env::var(name)
            .ok()
            .map(|n| n.parse::<u64>().expect(name))
    };
    let seeds: Vec<u64> = match (number(SEED), number(CASES)) {
        (Some(seed), _) => vec![seed],
        // Short enough to type.
        (None, Some(cases)) => (0..cases).map(|_| fastrand::u64(..1 << 32)).collect(),
        // The same ones each time, so the gate only fails on what changed.
        (None, None) => (0..20).collect(),
    };
    let mut tally = Tally::default();
    for seed in seeds {
        let store = fresh_store("swb_differential").await.expect("a log");
        if let Err(problem) = case(&store, seed, &mut tally).await {
            panic!("{SEED}={seed}\n{problem}");
        }
    }
    println!("{tally:?}");
}

/// How the statements went, to check the generator is worth running.
#[derive(Debug, Default)]
struct Tally {
    ran: u32,
    rejected: u32,
    may_fail: u32,
}

async fn case(store: &Store, seed: u64, tally: &mut Tally) -> Result<(), String> {
    let mut generator = Generator::new(seed);
    let mut log = Log::default();
    let mut history = String::new();
    // What every projection holds is read again after each change.
    let mut reads = Vec::new();
    let mut left = STATEMENTS;
    while left > 0 {
        let caller = generator.caller();
        let text = reads.pop().unwrap_or_else(|| {
            left -= 1;
            generator.statement()
        });
        let mut statement = parse(&text).map_err(|e| format!("doesn't parse: {e}\n{text}"))?;
        if let Statement::CreateSubscription(new) | Statement::AlterSubscription(new) =
            &mut statement[0]
            && let DeliverTo::Current(run) = &mut new.deliver_to
        {
            // As if a delivery of this key ran it.
            *run = Some(Run {
                subscription: "s0".to_owned(),
                key: "a".to_owned(),
                options: Map::new(),
            });
        }
        // As the server's projector would, but not always in time for a change.
        let is_late = !matches!(statement[0], Statement::Select(_)) && generator.is_late();
        while !is_late
            && store
                .project()
                .await
                .map_err(|e| format!("{history}\n{e:?}"))?
        {}
        stopped(store, &mut log)
            .await
            .map_err(|e| format!("{history}\n{e}"))?;
        if !matches!(statement[0], Statement::Select(_)) {
            undone(store, caller, &statement[0])
                .await
                .map_err(|e| format!("{history}-- {caller}\n{text};\n\n{e}"))?;
        }
        let expected = log.execute(caller, &statement[0]);
        let actual = store.execute(caller, &statement[0]).await;
        let difference = match (&expected, &actual) {
            (Ok(expected), Ok(actual)) => {
                tally.ran += 1;
                generator.applied();
                difference(expected, actual)
            }
            (Err(reference::Error::Rejected(_)), Err(Error::Rejected(_))) => {
                tally.rejected += 1;
                None
            }
            // Only a SELECT can run anyway: it leaves the two logs the same.
            (
                Err(reference::Error::MayFail(_)),
                Ok(Outcome::Rows { .. }) | Err(Error::Rejected(_)),
            ) => {
                tally.may_fail += 1;
                None
            }
            _ => Some(format!("reference: {expected:?}\n    store: {actual:?}")),
        };
        if let Some(difference) = difference {
            return Err(format!("{history}-- {caller}\n{text};\n\n{difference}"));
        }
        if !matches!(actual, Ok(Outcome::Rows { .. }) | Err(_)) {
            history += &format!("-- {caller}\n{text};\n");
            reads = generator.reads();
        }
    }
    Ok(())
}

/// Runs `statement` in a call that fails after it. What the log does next shows whether any of
/// it stayed.
async fn undone(store: &Store, caller: &str, statement: &Statement) -> Result<(), String> {
    let fails = parse("DROP EVENT no.such").expect("parses").remove(0);
    let call = [statement.clone(), fails];
    match store.run(caller, &call, &Offers::new()).await {
        Err(failure) if matches!(failure.error, Error::Rejected(_)) => Ok(()),
        ran => Err(format!("a call that has to fail: {ran:?}")),
    }
}

/// Tells `log` about the projections that stopped since it last heard.
async fn stopped(store: &Store, log: &mut Log) -> Result<(), String> {
    let text = format!(
        "SELECT _id, data FROM log WHERE _event = 'system.error' AND _position > {} \
         ORDER BY _position",
        log.head()
    );
    let select = parse(&text).map_err(|e| e.to_string())?;
    let Ok(Outcome::Rows { rows, .. }) = store.execute("ann", &select[0]).await else {
        return Err(format!("{text} fails"));
    };
    for row in rows {
        let (Some(Value::String(id)), Some(Value::Object(data))) =
            (row.get("_id"), row.get("data"))
        else {
            return Err(format!("not an event: {row:?}"));
        };
        log.stopped(id.clone(), data.clone())
            .map_err(|e| format!("{e:?}\n{data:?}"))?;
    }
    Ok(())
}

fn difference(expected: &reference::Outcome, actual: &Outcome) -> Option<String> {
    let position = |position: &usize| i64::try_from(*position).expect("a short log");
    let same = match (expected, actual) {
        (reference::Outcome::Rows(expected), Outcome::Rows { rows, truncated })
            if expected.len() == rows.len() || (*truncated && expected.len() > rows.len()) =>
        {
            let mut pairs = expected.iter().zip(rows);
            let (expected, actual) =
                pairs.find(|(expected, actual)| !same_row(expected, actual))?;
            return Some(format!("reference: {expected:?}\n    store: {actual:?}"));
        }
        (
            reference::Outcome::Changed { position: expected },
            Outcome::Changed {
                position: actual, ..
            }
            | Outcome::Defined {
                position: Some(actual),
                ..
            },
        ) => position(expected) == *actual,
        (reference::Outcome::Kept, Outcome::Defined { position: None, .. }) => true,
        (reference::Outcome::Skipped { next: expected }, Outcome::Key { next, .. }) => {
            expected.as_ref().map(position) == *next
        }
        (reference::Outcome::Inserted(expected), Outcome::Inserted(actual)) => {
            let expected = expected
                .iter()
                .map(|(at, duplicate)| (position(at), *duplicate));
            expected.eq(actual.iter().map(|event| (event.position, event.duplicate)))
        }
        _ => false,
    };
    (!same).then(|| format!("reference: {expected:?}\n    store: {actual:?}"))
}

fn same_row(expected: &Map<String, Value>, actual: &Map<String, Value>) -> bool {
    let actual = actual.iter().filter(|(name, _)| *name != "_recorded_at");
    let mut pairs = expected.iter().zip(actual.clone());
    expected.len() == actual.count()
        && pairs.all(|((name, expected), (actual_name, actual))| {
            let generated = name == "_id"
                && expected
                    .as_str()
                    .is_some_and(|id| id.starts_with(GENERATED));
            name == actual_name && (generated || json_equal(expected, actual))
        })
}

//! Writers racing on one log.

use std::sync::Arc;

use switchboard_conformance::{DATABASE_URL, fresh_store};
use switchboard_server::sql;
use switchboard_store::Outcome;

#[tokio::test(flavor = "multi_thread")]
async fn one_claim_wins_and_positions_have_no_gaps() {
    let url = std::env::var(DATABASE_URL).expect("SWITCHBOARD_DATABASE_URL: cargo xtask db");
    let store = Arc::new(fresh_store(&url, "swb_writers").await.expect("a fresh log"));
    let define = "CREATE EVENT a.claimed VERSION 1 (thread TEXT, UNIQUE (thread));
                  CREATE EVENT a.noted VERSION 1 (n INT)";
    sql::run(&store, "setup", define).await.expect("defined");

    let writers: Vec<_> = (0..16)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move {
                let caller = format!("writer-{n}");
                let claim = "INSERT INTO a.claimed (thread) VALUES ('17.5')";
                let claimed = sql::run(&store, &caller, claim).await.is_ok();
                let note = format!("INSERT INTO a.noted (n) VALUES ({n}), ({n})");
                sql::run(&store, &caller, &note).await.expect("noted");
                claimed
            })
        })
        .collect();
    let mut claims = 0;
    for writer in writers {
        claims += i32::from(writer.await.expect("finished"));
    }
    assert_eq!(claims, 1);

    let read = sql::run(&store, "reader", "SELECT _position FROM log").await;
    let Ok([Outcome::Rows { rows, .. }]) = read.as_deref() else {
        panic!("{read:?}");
    };
    let positions = rows.iter().map(|row| row["_position"].as_i64());
    assert!(positions.eq((1..=2 + 1 + 32).map(Some)));
}

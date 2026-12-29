//! Every task can be done, and doing nothing useful doesn't pass.

use switchboard_evals::{TASKS, answer, database_url, grade};

#[tokio::test]
async fn solutions_pass_and_nothing_else_does() {
    let url = database_url().expect("a database");
    for task in TASKS {
        if let Err(problem) = grade(&url, task, task.solution).await {
            panic!("{}: {problem}", task.name);
        }
        let idle = grade(&url, task, "SELECT _position FROM log LIMIT 0").await;
        assert!(idle.is_err(), "{} passes without doing it", task.name);
    }
}

#[test]
fn answers_come_out_of_code_blocks() {
    assert_eq!(answer("SELECT 1"), "SELECT 1");
    assert_eq!(answer("Sure:\n```sql\nSELECT 1\n```\n"), "\nSELECT 1\n");
    assert_eq!(answer("```\na\n```\nor\n```sql\nb\n```"), "\nb\n");
}

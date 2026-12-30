//! Every task can be done, and doing nothing useful doesn't pass.

use switchboard_evals::{TASKS, answer, grade};

#[tokio::test]
async fn solutions_pass_and_nothing_else_does() {
    for task in TASKS {
        if let Err(problem) = grade(task, task.solution).await {
            panic!("{}: {problem}", task.name);
        }
        // It moves the log on, or a check that waits for its own event would wait in vain.
        let idle = "CREATE EVENT idle.noise VERSION 1 (n INT); SELECT _position FROM log LIMIT 0";
        let idle = grade(task, idle).await;
        assert!(idle.is_err(), "{} passes without doing it", task.name);
    }
}

#[test]
fn answers_come_out_of_code_blocks() {
    assert_eq!(answer("SELECT 1"), "SELECT 1");
    assert_eq!(answer("Sure:\n```sql\nSELECT 1\n```\n"), "\nSELECT 1\n");
    assert_eq!(answer("```\na\n```\nor\n```sql\nb\n```"), "\nb\n");
}

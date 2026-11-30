use assert_cmd::cargo::cargo_bin_cmd;
use assert_cmd::{Command, cargo};
use cpclib_bndbuild::task::{InnerTask, TaskKind};
use serial_test::serial;
/// Test that all embedded tasks are properly classified
#[test]
#[serial]
fn test_task_classification() {
    let mut embedded_count = 0;
    let mut delegated_count = 0;
    let mut emulated_count = 0;

    for task in InnerTask::all() {
        match task.kind() {
            TaskKind::Embedded => {
                embedded_count += 1;
                println!("Embedded: {}", task);
            },
            TaskKind::Delegated => {
                delegated_count += 1;
                println!("Delegated: {}", task);
            },
            TaskKind::Emulated => {
                emulated_count += 1;
                println!("Emulated: {}", task);
            }
        }
    }

    println!("\nSummary:");
    println!("  Embedded: {}", embedded_count);
    println!("  Delegated: {}", delegated_count);
    println!("  Emulated: {}", emulated_count);

    // Ensure we have some tasks in each category
    assert!(
        embedded_count > 0,
        "Should have at least some embedded tasks"
    );
    assert!(
        delegated_count > 0,
        "Should have at least some delegated tasks"
    );
}

/// Test that all embedded commands properly handle --help option
#[test]
#[serial]
fn test_embedded_commands_help() {
    check_every_embedded_command_accepts("--help");
}

/// Test that all embedded commands properly handle --version option
#[test]
#[serial]
fn test_embedded_commands_version() {
    check_every_embedded_command_accepts("--version");
}

/// Run `bndbuild --direct <command> -- <flag>` for every embedded command,
/// all of them even when some fail, then fail with the list of those that
/// did not exit successfully - so one broken command does not hide the others.
fn check_every_embedded_command_accepts(flag: &str) {
    let mut failures = Vec::new();
    let mut tried = 0;

    for task in InnerTask::all() {
        if task.kind() != TaskKind::Embedded {
            continue;
        }
        let command_name = get_command_name(&task);
        tried += 1;
        println!("Testing {flag} for: {command_name}");

        let output = cargo_bin_cmd!("bndbuild")
            .arg("--direct")
            .arg(&command_name)
            .arg("--")
            .arg(flag)
            .output();

        let failure = match output {
            Ok(output) if output.status.success() => None,
            Ok(output) => {
                // the end of stderr is where the reason is
                let stderr = String::from_utf8_lossy(&output.stderr);
                let lines = stderr.trim_end().lines().collect::<Vec<_>>();
                let tail = lines[lines.len().saturating_sub(5)..].join("\n    ");
                Some(format!("{}\n    {tail}", output.status))
            },
            Err(e) => Some(format!("could not run bndbuild: {e}"))
        };
        if let Some(failure) = failure {
            println!("  FAILED: {failure}");
            failures.push(format!(
                "bndbuild --direct {command_name} -- {flag}: {failure}"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "{} of the {tried} embedded commands failed with {flag}:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Helper function to extract the command name from an InnerTask
fn get_command_name(task: &InnerTask) -> String {
    // Convert the task to string representation and extract the command
    let task_str = format!("{}", task);
    task_str
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches('-')
        .to_string()
}

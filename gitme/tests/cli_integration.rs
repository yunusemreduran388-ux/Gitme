//! Black-box integration tests: invoke the actual compiled `gitme` binary
//! as a subprocess via `assert_cmd`, exactly the way an end user would.
//!
//! These are the tests that will catch anything unit tests can't: clap
//! argument-parsing bugs, wrong exit codes, and process-level plumbing
//! that only exists in `main.rs`.

use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use tempfile::tempdir;

fn gitme_cmd() -> Command {
    Command::cargo_bin("gitme").expect("gitme binary must build")
}

#[test]
fn init_creates_repository_and_prints_confirmation() {
    let dir = tempdir().unwrap();
    gitme_cmd()
        .current_dir(dir.path())
        .arg("init")
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized empty gitme repository"));

    assert!(dir.path().join(".gitme").is_dir());
    assert!(dir.path().join(".gitme/objects").is_dir());
}

#[test]
fn init_twice_fails_with_nonzero_exit() {
    let dir = tempdir().unwrap();
    gitme_cmd().current_dir(dir.path()).arg("init").assert().success();
    gitme_cmd()
        .current_dir(dir.path())
        .arg("init")
        .assert()
        .failure()
        .stderr(predicate::str::contains("already"));
}

#[test]
fn commands_outside_repo_fail_clearly() {
    let dir = tempdir().unwrap();
    gitme_cmd()
        .current_dir(dir.path())
        .arg("status")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Not a gitme repository"));
}

#[test]
fn full_workflow_init_add_commit_log_status() {
    let dir = tempdir().unwrap();

    gitme_cmd().current_dir(dir.path()).arg("init").assert().success();

    fs::write(dir.path().join("README.md"), "# gitme\n\nA VCS.").unwrap();
    gitme_cmd()
        .current_dir(dir.path())
        .args(["add", "README.md"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Staged 1 file"));

    gitme_cmd()
        .current_dir(dir.path())
        .args(["commit", "-m", "Initial commit"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Initial commit"));

    gitme_cmd()
        .current_dir(dir.path())
        .arg("log")
        .assert()
        .success()
        .stdout(predicate::str::contains("Initial commit"))
        .stdout(predicate::str::contains("commit "));

    gitme_cmd()
        .current_dir(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("On branch main"));
}

#[test]
fn commit_without_staged_changes_fails() {
    let dir = tempdir().unwrap();
    gitme_cmd().current_dir(dir.path()).arg("init").assert().success();

    gitme_cmd()
        .current_dir(dir.path())
        .args(["commit", "-m", "nothing to commit"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Nothing staged"));
}

#[test]
fn add_missing_file_fails_with_clear_message() {
    let dir = tempdir().unwrap();
    gitme_cmd().current_dir(dir.path()).arg("init").assert().success();

    gitme_cmd()
        .current_dir(dir.path())
        .args(["add", "nonexistent.txt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not exist"));
}

#[test]
fn log_before_any_commit_fails() {
    let dir = tempdir().unwrap();
    gitme_cmd().current_dir(dir.path()).arg("init").assert().success();

    gitme_cmd()
        .current_dir(dir.path())
        .arg("log")
        .assert()
        .failure()
        .stderr(predicate::str::contains("No commits yet"));
}

#[test]
fn run_script_end_to_end_via_binary() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join(".gitmescript"),
        "auto_init\nset_remote ssh://homeserver/gitme_repos/demo\nignore build/\nignore *.tmp\n",
    )
    .unwrap();

    gitme_cmd()
        .current_dir(dir.path())
        .args(["run-script", ".gitmescript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized new gitme repository"))
        .stdout(predicate::str::contains("Script execution complete"));

    assert!(dir.path().join(".gitme").is_dir());

    let config = fs::read_to_string(dir.path().join(".gitme/config")).unwrap();
    assert!(config.contains("ssh://homeserver/gitme_repos/demo"));

    let ignore = fs::read_to_string(dir.path().join(".gitmeignore")).unwrap();
    assert!(ignore.contains("build/"));
    assert!(ignore.contains("*.tmp"));
}

#[test]
fn run_script_with_syntax_error_fails_with_line_number() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("bad.gitmescript"),
        "auto_init\nnonsense_instruction here\n",
    )
    .unwrap();

    gitme_cmd()
        .current_dir(dir.path())
        .args(["run-script", "bad.gitmescript"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("line 2"));
}

#[test]
fn multiple_commits_build_linear_history() {
    let dir = tempdir().unwrap();
    gitme_cmd().current_dir(dir.path()).arg("init").assert().success();

    for i in 1..=3 {
        fs::write(dir.path().join("counter.txt"), format!("version {}", i)).unwrap();
        gitme_cmd()
            .current_dir(dir.path())
            .args(["add", "counter.txt"])
            .assert()
            .success();
        gitme_cmd()
            .current_dir(dir.path())
            .args(["commit", "-m", &format!("Version {}", i)])
            .assert()
            .success();
    }

    let output = gitme_cmd().current_dir(dir.path()).arg("log").assert().success();
    let stdout = String::from_utf8(output.get_output().stdout.clone()).unwrap();

    assert!(stdout.contains("Version 1"));
    assert!(stdout.contains("Version 2"));
    assert!(stdout.contains("Version 3"));
    // Three distinct commit hashes should appear.
    assert_eq!(stdout.matches("commit ").count(), 3);
}

#[test]
fn subcommand_works_from_nested_subdirectory() {
    let dir = tempdir().unwrap();
    gitme_cmd().current_dir(dir.path()).arg("init").assert().success();

    let nested = dir.path().join("a/b/c");
    fs::create_dir_all(&nested).unwrap();

    // Running `status` from deep inside the worktree must still find the
    // repository via upward discovery.
    gitme_cmd()
        .current_dir(&nested)
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("On branch main"));
}

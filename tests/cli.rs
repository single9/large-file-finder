//! Runs the built binary on temporary directory trees.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

fn write(root: &Path, name: &str, size: usize) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; size]).unwrap();
}

/// 1,660 bytes in 5 files and 4 directories.
fn sample_tree() -> TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "top.bin", 1000);
    write(root, "a/one.txt", 10);
    write(root, "a/deep/two.TXT", 200);
    write(root, "b/three.log", 50);
    write(root, "node_modules/lib.js", 400);
    temp
}

fn lff(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lff"))
        .args(args)
        .arg(root)
        .env_remove("NO_COLOR")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn json(root: &Path, args: &[&str]) -> Value {
    let output = lff(root, &[args, &["--json"]].concat());
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// `(path relative to root, size)` of every reported entry.
fn entries(root: &Path, document: &Value) -> Vec<(String, u64)> {
    let entries = document["entries"].as_array().unwrap();
    entries
        .iter()
        .map(|entry| {
            let path = Path::new(entry["path"].as_str().unwrap());
            let path = path.strip_prefix(root).unwrap().to_str().unwrap();
            (path.replace('\\', "/"), entry["size"].as_u64().unwrap())
        })
        .collect()
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

#[test]
fn list_is_sorted_and_keeps_stdout_clean() {
    let temp = sample_tree();
    let output = lff(temp.path(), &["--list", "-n", "2"]);
    assert_eq!(output.status.code(), Some(0));
    let lines: Vec<&str> = stdout(&output).lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains("SIZE") && lines[0].contains("PATH"));
    assert!(lines[1].contains("60.2%") && lines[1].ends_with("top.bin"));
    assert!(lines[2].ends_with("lib.js"));
    assert!(!stdout(&output).contains(['\x1b', '█', '░']));
    assert!(stderr(&output).starts_with("5 files · 4 dirs · 1.66 kB total · "));
}

#[test]
fn missing_root_fails() {
    let temp = tempfile::tempdir().unwrap();
    let output = lff(&temp.path().join("missing"), &["--list"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).starts_with("error: "));
}

#[cfg(unix)]
#[test]
fn only_an_unreadable_root_is_fatal() {
    use std::os::unix::fs::PermissionsExt;
    let temp = sample_tree();
    let locked = temp.path().join("a");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Root may read everything, in which case there is nothing to test.
    let enforced = fs::read_dir(&locked).is_err();
    let direct = lff(&locked, &["--list"]);
    let parent = lff(temp.path(), &["--list", "--json"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if !enforced {
        return;
    }

    assert_eq!(direct.status.code(), Some(1));
    assert!(stderr(&direct).starts_with("error: "));
    assert_eq!(parent.status.code(), Some(0));
    assert!(stderr(&parent).starts_with("warning: "));
    let document: Value = serde_json::from_slice(&parent.stdout).unwrap();
    assert_eq!(document["summary"]["errors"], 1);
    assert_eq!(document["summary"]["size"], 1450);
}

#[test]
fn interactive_mode_needs_a_terminal() {
    let temp = sample_tree();
    let output = lff(temp.path(), &[]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stderr(&output).trim_end(),
        "error: interactive mode needs a terminal; use --list"
    );
}

#[test]
fn usage_errors_exit_with_2() {
    let temp = sample_tree();
    for args in [
        &["--list", "--min-size=NaN"][..],
        &["--list", "--min-size=-1"],
        &["--dirs", "--all"],
        &["--older-than", "5"],
        &["--types", "--sort", "modified"],
    ] {
        let output = lff(temp.path(), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn json_describes_entries_and_totals() {
    let temp = sample_tree();
    let document = json(temp.path(), &["--list", "-n", "1"]);
    assert_eq!(document["report"], "files");
    let entry = &document["entries"][0];
    assert_eq!(entry["type"], "file");
    assert_eq!(entry["extension"], "bin");
    assert_eq!(entry["size"], 1000);
    assert!(entry["disk_size"].is_u64());
    let modified = entry["modified"].as_str().unwrap();
    assert!(modified.len() == 20 && modified.ends_with('Z'));

    let summary = &document["summary"];
    assert_eq!(summary["files"], 5);
    assert_eq!(summary["directories"], 4);
    assert_eq!(summary["size"], 1660);
    assert_eq!(summary["errors"], 0);
    assert_eq!(summary["largest_file"]["path"], entry["path"]);
}

#[test]
fn every_report_kind_is_valid_json() {
    let temp = sample_tree();
    for (flag, kind) in [
        ("--dirs", "dirs"),
        ("--all", "all"),
        ("--types", "types"),
        ("--summary", "summary"),
    ] {
        let document = json(temp.path(), &[flag]);
        assert_eq!(document["report"], kind);
        assert_eq!(document["summary"]["size"], 1660);
    }
    let types = json(temp.path(), &["--types"]);
    assert_eq!(types["types"][2]["extension"], "txt");
    assert_eq!(types["types"][2]["files"], 2);
    assert_eq!(types["types"][2]["size"], 210);
}

#[test]
fn max_depth_limits_rows_but_not_directory_totals() {
    let temp = sample_tree();
    let root = temp.path();
    let all = json(root, &["--dirs"]);
    assert_eq!(
        entries(root, &all),
        [
            ("node_modules".into(), 400),
            ("a".into(), 210),
            ("a/deep".into(), 200),
            ("b".into(), 50),
        ]
    );
    let shallow = json(root, &["--dirs", "--max-depth", "1"]);
    assert_eq!(
        entries(root, &shallow),
        [
            ("node_modules".into(), 400),
            ("a".into(), 210),
            ("b".into(), 50),
        ]
    );
    assert_eq!(shallow["summary"]["size"], 1660);
}

#[test]
fn exclude_prunes_directories_and_files() {
    let temp = sample_tree();
    let args = ["--all", "--exclude", "node_*", "--exclude", "*.bin"];
    let document = json(temp.path(), &args);
    assert_eq!(document["summary"]["size"], 260);
    assert_eq!(document["summary"]["directories"], 3);
    assert!(
        entries(temp.path(), &document)
            .iter()
            .all(|(path, _)| !path.contains("node_modules") && path != "top.bin")
    );
}

#[test]
fn extension_filter_applies_to_directory_totals() {
    let temp = sample_tree();
    let document = json(temp.path(), &["--dirs", "-e", ".txt,LOG"]);
    assert_eq!(
        entries(temp.path(), &document),
        [("a".into(), 210), ("a/deep".into(), 200), ("b".into(), 50),]
    );
}

#[test]
fn sort_and_reverse() {
    let temp = sample_tree();
    let names = |args: &[&str]| -> Vec<String> {
        let document = json(temp.path(), args);
        let entries = entries(temp.path(), &document);
        entries.into_iter().map(|(path, _)| path).collect()
    };
    assert_eq!(
        names(&["--sort", "name", "-n", "2"]),
        ["node_modules/lib.js", "a/one.txt"]
    );
    assert_eq!(names(&["--reverse", "-n", "1"]), ["a/one.txt"]);
}

#[test]
fn no_results_is_not_an_error() {
    let temp = sample_tree();
    let output = lff(temp.path(), &["--list", "-s", "1GiB"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("no matching files found"));
}

#[test]
fn color_can_be_forced() {
    let temp = sample_tree();
    let colored = lff(temp.path(), &["--color", "always"]);
    assert!(stdout(&colored).contains("\x1b["));
    let plain = lff(temp.path(), &["--color", "auto"]);
    assert!(!stdout(&plain).contains("\x1b["));
}

#[test]
fn closed_pipe_is_not_an_error() {
    let temp = tempfile::tempdir().unwrap();
    // Together far more than a pipe buffer holds.
    for i in 0..1500 {
        fs::write(temp.path().join(format!("{i:0>100}")), "x").unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_lff"))
        .args(["--list", "-n", "2000"])
        .arg(temp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    // The reader is dropped, and the pipe closed, right after the first line.
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(line.contains("PATH"));
    assert_eq!(output.status.code(), Some(0));
    assert!(!stderr(&output).contains("panicked"), "{output:?}");
}

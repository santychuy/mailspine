use std::path::PathBuf;
use std::process::{Command, Output};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("mailspine-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_mailspine"))
            .arg("--data-dir")
            .arg(&self.0)
            .args(args)
            .env_remove("MAILSPINE_PASSWORD")
            .output()
            .expect("the binary runs")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn json_output_is_exactly_one_value() {
    let out = Dir::new("list").run(&["--json", "account", "list"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "[]\n");
}

#[test]
fn adding_without_a_password_source_explains_both() {
    let out = Dir::new("nopass").run(&[
        "account",
        "add",
        "--email",
        "a@b.test",
        "--imap-host",
        "127.0.0.1",
        "--smtp-host",
        "127.0.0.1",
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr.contains("MAILSPINE_PASSWORD") && stderr.contains("--password-stdin"),
        "{stderr}"
    );
}

#[test]
fn an_engine_error_with_json_prints_the_error_object() {
    let out = Dir::new("notfound").run(&["--json", "account", "remove", "99"]);
    assert_eq!(out.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout is one JSON value");
    assert_eq!(value["error"]["kind"], "not_found");
    assert!(value["error"]["message"].is_string());
}

#[test]
fn permission_levels_are_named_as_documented() {
    let dir = Dir::new("levels");
    for level in ["read-only", "read_only", "approval", "full"] {
        let out = dir.run(&["account", "set-permission", "99", level]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{level} is accepted, then the account is not found"
        );
    }
}

#[test]
fn bad_arguments_exit_with_2() {
    let out = Dir::new("args").run(&["send"]);
    assert_eq!(out.status.code(), Some(2));
}

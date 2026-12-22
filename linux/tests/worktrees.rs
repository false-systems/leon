use std::process::Command;

#[test]
fn two_names_for_one_clone_do_not_write_a_report() {
    let dir = std::env::temp_dir().join(format!(
        "leon-report-{}-{}",
        std::process::id(),
        std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    let command = |name: &str| {
        let mut cmd = Command::new(name);
        cmd.current_dir(&dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        cmd
    };
    assert!(
        command("git")
            .args(["init", "-q", "first"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        command("git")
            .args([
                "-C",
                "first",
                "worktree",
                "add",
                "--orphan",
                "-b",
                "other",
                "-q",
                "../second"
            ])
            .status()
            .unwrap()
            .success()
    );
    let result = command(env!("CARGO_BIN_EXE_leon-report"))
        .args(["result.json", "first", "second"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("same Git clone"));
    assert!(!dir.join("result.json").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

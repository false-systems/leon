//! The desktop installer, driven end to end through the real `leon install`
//! subcommand. Ported from the shell-installer suite: every assertion the
//! shell earned is kept, and the injection-based cases now fail through
//! read-only directories, non-executable targets and pre-held temporary
//! names, which is how the Rust implementation can be made to fail.
//!
//! These run on macOS as well: `desktop-file-validate` and `gio` are used
//! when present and skipped when not, so the desktop-parser checks live
//! where a desktop exists.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn test_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "{name}-{}-{}",
        std::process::id(),
        std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
    ));
    fs::create_dir(&path).unwrap();
    path
}

fn write_executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn plain_executable(path: &Path) {
    write_executable(path, "#!/bin/sh\nexit 0\n");
}

fn installer(prefix: &Path, home: &Path, executable: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_leon"));
    command
        .arg("install")
        .env("PREFIX", prefix)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("LEON_BIN", executable);
    command
}

fn say(output: &std::process::Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn desktop_installer_preserves_the_matching_app_id_and_icons() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let desktop = fs::read_to_string(root.join("packaging/leon.desktop")).unwrap();
    for line in [
        "Type=Application",
        "Name=trans LEON express",
        "Exec=leon",
        "TryExec=leon",
        "Icon=leon",
        "StartupWMClass=leon",
    ] {
        assert!(
            desktop.lines().any(|candidate| candidate == line),
            "missing desktop entry: {line}"
        );
    }
    let ui = fs::read_to_string(root.join("src/ui.rs")).unwrap();
    assert!(ui.contains("app_id: Some(\"leon\".into())"));
    assert!(ui.contains("include_bytes!(\"../packaging/icons/leon-64.png\")"));
    assert!(ui.contains(".child(app_icon(22.))"));

    let prefix = test_dir("leon-desktop-test");
    let executable = prefix.join("bin with spaces/leon");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    plain_executable(&executable);
    let installed = installer(&prefix, &prefix, &executable).output().unwrap();
    assert!(installed.status.success(), "{}", say(&installed));
    assert!(String::from_utf8_lossy(&installed.stderr).contains("no Leon checkout is configured"));
    // The installer resolves the prefix, so the entry names the complete path.
    let prefix = fs::canonicalize(&prefix).unwrap();
    let launcher = prefix.join("share/leon/leon");
    assert_eq!(
        fs::read_link(&launcher).unwrap(),
        fs::canonicalize(&executable).unwrap()
    );
    let expected = desktop
        .replacen("Exec=leon", &format!("Exec=\"{}\"", launcher.display()), 1)
        .replacen(
            "TryExec=leon",
            &format!("TryExec={}", launcher.display()),
            1,
        )
        .replacen(
            "Icon=leon",
            &format!(
                "Icon={}/share/icons/hicolor/256x256/apps/leon.png",
                prefix.display()
            ),
            1,
        );
    assert_eq!(
        fs::read_to_string(prefix.join("share/applications/leon.desktop")).unwrap(),
        expected
    );

    for size in [16_u32, 32, 48, 64, 128, 256, 512] {
        let source = fs::read(root.join(format!("packaging/icons/leon-{size}.png"))).unwrap();
        assert!(source.len() > 24);
        assert_eq!(&source[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&source[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(source[16..20].try_into().unwrap()), size);
        assert_eq!(u32::from_be_bytes(source[20..24].try_into().unwrap()), size);
        let installed =
            fs::read(prefix.join(format!("share/icons/hicolor/{size}x{size}/apps/leon.png")))
                .unwrap();
        assert_eq!(installed, source);
    }
    fs::remove_dir_all(prefix).unwrap();
}

#[test]
fn desktop_installer_launches_special_character_executable_paths() {
    let temporary = test_dir("leon-desktop-special-test");
    for (index, name) in [
        "space leon",
        "quote\"leon",
        "dollar$leon",
        "backtick`leon",
        "slash\\leon",
        "percent%leon",
        "equal=leon",
    ]
    .iter()
    .enumerate()
    {
        let case = temporary.join(format!("case-{index}"));
        fs::create_dir(&case).unwrap();
        let executable = case.join(name);
        let marker = case.join("marker");
        write_executable(
            &executable,
            &format!("#!/bin/sh\nprintf 'ran\\n' > \"{}\"\n", marker.display()),
        );
        let prefix = case.join("prefix");
        let installed = installer(&prefix, &case, &executable).output().unwrap();
        assert!(installed.status.success(), "{name:?}: {}", say(&installed));
        let launcher = prefix.join("share/leon/leon");
        assert_eq!(
            fs::read_link(&launcher).unwrap(),
            fs::canonicalize(&executable).unwrap(),
            "{name:?}"
        );
        let desktop = prefix.join("share/applications/leon.desktop");
        match Command::new("desktop-file-validate").arg(&desktop).output() {
            Ok(validated) => assert!(
                validated.status.success(),
                "{name:?}: {}",
                String::from_utf8_lossy(&validated.stderr)
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("desktop-file-validate for {name:?}: {error}"),
        }
        match Command::new("gio").arg("launch").arg(&desktop).output() {
            Ok(launched) => {
                let said = String::from_utf8_lossy(&launched.stderr);
                if said.contains("not currently supported on this platform") {
                    // A gio built without launch support (macOS) cannot execute
                    // the entry; the desktop parsers above already read it.
                } else {
                    assert!(launched.status.success(), "{name:?}: {said}");
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while !marker.exists() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    assert!(marker.exists(), "gio did not execute {name:?}");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("gio launch for {name:?}: {error}"),
        }
        fs::remove_dir_all(&case).unwrap();
    }
    fs::remove_dir_all(temporary).unwrap();
}

#[test]
fn desktop_installer_refuses_an_unlaunchable_percent_prefix() {
    let temporary = test_dir("leon-desktop-percent-prefix-test");
    let executable = temporary.join("leon");
    plain_executable(&executable);

    let prefix = temporary.join("percent%prefix");
    let installed = installer(&prefix, &temporary, &executable)
        .output()
        .unwrap();
    assert!(!installed.status.success(), "{}", say(&installed));
    assert!(String::from_utf8_lossy(&installed.stderr).contains("prefix contains %"));
    assert!(!prefix.join("share").exists());

    let canonical = temporary.join("canonical%prefix");
    fs::create_dir(&canonical).unwrap();
    let alias = temporary.join("prefix-alias");
    symlink(&canonical, &alias).unwrap();
    let installed = installer(&alias, &temporary, &executable).output().unwrap();
    assert!(!installed.status.success(), "{}", say(&installed));
    assert!(String::from_utf8_lossy(&installed.stderr).contains("prefix contains %"));
    assert!(!canonical.join("share").exists());
    fs::remove_dir_all(temporary).unwrap();
}

#[test]
fn desktop_installer_refuses_lf_in_raw_and_canonical_paths() {
    let temporary = test_dir("leon-desktop-lf-prefix-test");
    let executable = temporary.join("leon");
    plain_executable(&executable);
    let assert_refused = |installed: &std::process::Output, prefix: &Path| {
        assert!(!installed.status.success(), "{}", say(installed));
        assert!(
            String::from_utf8_lossy(&installed.stderr).contains("unsupported control characters")
        );
        assert!(
            !prefix.join("share").exists(),
            "installer created a share directory under {prefix:?}"
        );
    };

    let prefix = temporary.join("raw\nprefix");
    assert_refused(
        &installer(&prefix, &temporary, &executable)
            .output()
            .unwrap(),
        &prefix,
    );

    let canonical = temporary.join("canonical\nprefix");
    fs::create_dir(&canonical).unwrap();
    let alias = temporary.join("prefix-alias");
    symlink(&canonical, &alias).unwrap();
    assert_refused(
        &installer(&alias, &temporary, &executable).output().unwrap(),
        &canonical,
    );

    let raw_executable = temporary.join("raw\nleon");
    plain_executable(&raw_executable);
    let prefix = temporary.join("raw-executable-prefix");
    assert_refused(
        &installer(&prefix, &temporary, &raw_executable)
            .output()
            .unwrap(),
        &prefix,
    );

    let canonical_bin = temporary.join("canonical\nbin");
    fs::create_dir(&canonical_bin).unwrap();
    let canonical_executable = canonical_bin.join("leon");
    plain_executable(&canonical_executable);
    let bin_alias = temporary.join("bin-alias");
    symlink(&canonical_bin, &bin_alias).unwrap();
    let prefix = temporary.join("canonical-executable-prefix");
    assert_refused(
        &installer(&prefix, &temporary, &bin_alias.join("leon"))
            .output()
            .unwrap(),
        &prefix,
    );
    fs::remove_dir_all(temporary).unwrap();
}

#[test]
fn desktop_installer_refuses_a_missing_executable_before_writing() {
    let prefix = test_dir("leon-desktop-missing-test");
    let installed = installer(&prefix, &prefix, &prefix.join("missing/leon"))
        .output()
        .unwrap();
    assert!(!installed.status.success(), "{}", say(&installed));
    assert!(String::from_utf8_lossy(&installed.stderr).contains("Leon executable not found"));
    assert!(!prefix.join("share").exists());
    fs::remove_dir_all(prefix).unwrap();
}

#[test]
fn desktop_installer_refuses_an_existing_launcher_directory() {
    let temporary = test_dir("leon-desktop-directory-test");
    let executable = temporary.join("leon");
    plain_executable(&executable);
    let prefix = temporary.join("prefix");
    let launcher = prefix.join("share/leon/leon");
    fs::create_dir_all(&launcher).unwrap();

    let installed = installer(&prefix, &temporary, &executable)
        .output()
        .unwrap();
    assert!(!installed.status.success(), "{}", say(&installed));
    assert!(String::from_utf8_lossy(&installed.stderr).contains("existing directory"));
    assert!(fs::symlink_metadata(&launcher).unwrap().is_dir());
    assert!(!prefix.join("share/applications").exists());
    fs::remove_dir_all(temporary).unwrap();
}

// The shell suite injected a failing mv; the Rust implementation is made to
// fail the same way it can be: the launcher directory refuses new links.
#[test]
fn desktop_installer_preserves_the_old_launcher_when_replacement_fails() {
    let temporary = test_dir("leon-desktop-replacement-test");
    let old_executable = temporary.join("old-leon");
    let new_executable = temporary.join("new-leon");
    plain_executable(&old_executable);
    plain_executable(&new_executable);
    let prefix = temporary.join("prefix");
    let launcher = prefix.join("share/leon/leon");
    fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    symlink(fs::canonicalize(&old_executable).unwrap(), &launcher).unwrap();

    let share = launcher.parent().unwrap();
    fs::set_permissions(share, fs::Permissions::from_mode(0o555)).unwrap();
    let installed = installer(&prefix, &temporary, &new_executable)
        .output()
        .unwrap();
    fs::set_permissions(share, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!installed.status.success(), "{}", say(&installed));
    assert!(
        String::from_utf8_lossy(&installed.stderr).contains("temporary launcher creation failed")
    );
    assert_eq!(
        fs::read_link(&launcher).unwrap(),
        fs::canonicalize(&old_executable).unwrap()
    );
    let entries = fs::read_dir(share)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(entries.len(), 1, "no temporary launcher was left behind");
    assert_eq!(entries[0].path(), launcher);
    assert!(!prefix.join("share/applications/leon.desktop").exists());

    let installed = installer(&prefix, &temporary, &new_executable)
        .output()
        .unwrap();
    assert!(installed.status.success(), "{}", say(&installed));
    assert_eq!(
        fs::read_link(&launcher).unwrap(),
        fs::canonicalize(&new_executable).unwrap()
    );
    fs::remove_dir_all(temporary).unwrap();
}

#[test]
fn desktop_installer_refuses_controls_behind_final_executable_symlinks() {
    let temporary = test_dir("leon-desktop-final-symlink-control");
    for (index, name) in ["final\nleon", "final\tleon", "final-leon\n"]
        .into_iter()
        .enumerate()
    {
        let case = temporary.join(format!("case-{index}"));
        fs::create_dir(&case).unwrap();
        let target = case.join(name);
        plain_executable(&target);
        let clean = case.join("clean-leon");
        symlink(&target, &clean).unwrap();
        let prefix = case.join("prefix");
        let installed = installer(&prefix, &case, &clean).output().unwrap();
        assert!(!installed.status.success(), "{name:?}: {}", say(&installed));
        assert!(
            String::from_utf8_lossy(&installed.stderr)
                .contains("Leon executable path contains unsupported control characters"),
            "{name:?}: stderr:\n{}",
            String::from_utf8_lossy(&installed.stderr)
        );
        assert!(!prefix.join("share").exists());
    }
    fs::remove_dir_all(temporary).unwrap();
}

#[test]
fn desktop_installer_canonicalizes_the_complete_final_executable_symlink() {
    let temporary = test_dir("leon-desktop-final-symlink-success");
    let case = temporary.join("case");
    fs::create_dir(&case).unwrap();
    let target = case.join("real leon%");
    plain_executable(&target);
    let clean = case.join("clean-leon");
    symlink("real leon%", &clean).unwrap();
    let prefix = case.join("prefix");
    let installed = installer(&prefix, &case, &clean).output().unwrap();
    assert!(installed.status.success(), "{}", say(&installed));
    assert_eq!(
        fs::read_link(prefix.join("share/leon/leon")).unwrap(),
        fs::canonicalize(&target).unwrap()
    );
    fs::remove_dir_all(temporary).unwrap();
}

#[test]
fn desktop_installer_handles_symlink_directory_destinations_safely() {
    let temporary = test_dir("leon-desktop-symlink-directory");
    let executable = temporary.join("leon");
    plain_executable(&executable);

    let prefix = temporary.join("supported");
    let launcher = prefix.join("share/leon/leon");
    fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    let destination = temporary.join("supported-destination");
    fs::create_dir(&destination).unwrap();
    symlink(&destination, &launcher).unwrap();
    let installed = installer(&prefix, &temporary, &executable)
        .output()
        .unwrap();
    assert!(installed.status.success(), "{}", say(&installed));
    assert_eq!(
        fs::read_link(&launcher).unwrap(),
        fs::canonicalize(&executable).unwrap()
    );
    assert!(
        fs::symlink_metadata(&launcher)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    fs::remove_dir_all(temporary).unwrap();
}

// The shell failed when its single temporary name was taken; the Rust
// implementation steps around held names, so an install with competitors
// present succeeds and every competitor survives.
#[test]
fn desktop_installer_steps_around_held_temporary_names() {
    let temporary = test_dir("leon-desktop-ln-race");
    let old_executable = temporary.join("old-leon");
    let new_executable = temporary.join("new-leon");
    plain_executable(&old_executable);
    plain_executable(&new_executable);
    let prefix = temporary.join("prefix");
    let launcher = prefix.join("share/leon/leon");
    let share = launcher.parent().unwrap();
    fs::create_dir_all(share).unwrap();
    symlink(fs::canonicalize(&old_executable).unwrap(), &launcher).unwrap();

    let unsuffixed = share.join(format!("leon.tmp.{}", std::process::id()));
    fs::write(&unsuffixed, "competitor\n").unwrap();
    let suffixed = share.join(format!("leon.tmp.{}.0", std::process::id()));
    fs::write(&suffixed, "competitor too\n").unwrap();

    let installed = installer(&prefix, &temporary, &new_executable)
        .output()
        .unwrap();
    assert!(installed.status.success(), "{}", say(&installed));
    assert_eq!(fs::read_to_string(&unsuffixed).unwrap(), "competitor\n");
    assert_eq!(fs::read_to_string(&suffixed).unwrap(), "competitor too\n");
    assert_eq!(
        fs::read_link(&launcher).unwrap(),
        fs::canonicalize(&new_executable).unwrap()
    );
    fs::remove_dir_all(temporary).unwrap();
}

// The shell suite made realpath chmod the target mid-resolution; the same
// guarantee is pinned by pointing LEON_BIN at a link whose target is not
// executable: the check after resolution refuses it.
#[test]
fn desktop_installer_rechecks_executable_after_canonicalization() {
    let temporary = test_dir("leon-desktop-executable-recheck");
    let target = temporary.join("target-leon");
    fs::write(&target, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    let clean = temporary.join("clean-leon");
    symlink(&target, &clean).unwrap();
    let prefix = temporary.join("prefix");
    let installed = installer(&prefix, &temporary, &clean).output().unwrap();
    assert!(!installed.status.success(), "{}", say(&installed));
    assert!(String::from_utf8_lossy(&installed.stderr).contains("after path resolution"));
    assert!(!prefix.join("share").exists());
    fs::remove_dir_all(temporary).unwrap();
}

// The finding that started the port: an executable already at the launcher
// path must be refused end to end, not deleted and replaced by a link
// pointing at itself.
#[test]
fn desktop_installer_refuses_when_the_executable_is_the_launcher() {
    let temporary = test_dir("leon-desktop-self");
    let prefix = temporary.join("prefix");
    let launcher = prefix.join("share/leon/leon");
    fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    write_executable(&launcher, "#!/bin/sh\nexec true\n");
    let before = fs::read(&launcher).unwrap();
    let installed = installer(&prefix, &temporary, &launcher).output().unwrap();
    assert!(!installed.status.success(), "{}", say(&installed));
    assert!(String::from_utf8_lossy(&installed.stderr).contains("launcher path itself"));
    assert!(fs::symlink_metadata(&launcher).unwrap().is_file());
    assert_eq!(fs::read(&launcher).unwrap(), before);
    assert!(!prefix.join("share/applications/leon.desktop").exists());
    fs::remove_dir_all(temporary).unwrap();
}

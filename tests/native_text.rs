#[path = "../src/fonts.rs"]
mod fonts;

fn main() {
    #[cfg(target_os = "linux")]
    linux_startup();
    let app = gpui::Application::headless();
    let text = app.text_system();
    fonts::load(&text);
    let names = text.all_font_names();
    for family in ["Geist", "Geist Mono"] {
        let id = text.resolve_font(&gpui::font(family));
        // macOS returns ink bounds. Cosmic Text on Linux returns advances,
        // which must be identical for Geist Mono but not for Geist.
        let width = |ch| {
            text.typographic_bounds(id, gpui::px(24.), ch)
                .unwrap()
                .size
                .width
        };
        if cfg!(target_os = "linux") && family == "Geist Mono" {
            assert_ne!(id, text.resolve_font(&gpui::font("Geist")));
            assert!(width('i') > gpui::px(0.));
            assert_eq!(width('W'), width('i'));
        } else {
            assert!(width('W') > width('i'), "{family} has placeholder glyphs");
        }
        assert!(names.iter().any(|name| name == family), "missing {family}");
    }
}

#[cfg(target_os = "linux")]
fn linux_startup() {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    let dir = std::env::temp_dir().join(format!("leon-startup-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let repo = dir.join("first-checkout");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()
            .unwrap()
            .success()
    );
    let config = dir.join("config/leon");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("checkouts.json"),
        serde_json::to_vec(&[&repo]).unwrap(),
    )
    .unwrap();
    let mut leon = Command::new(env!("CARGO_BIN_EXE_leon"));
    leon.current_dir(&dir)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_STATE_HOME", dir.join("state"));
    let gui = leon.output().unwrap();
    assert_eq!(gui.status.code(), Some(1), "{gui:?}");
    assert!(String::from_utf8_lossy(&gui.stderr).contains("--check"));
    let report = leon.arg("--check").output().unwrap();
    assert!(report.status.success(), "{report:?}");
    assert!(String::from_utf8_lossy(&report.stdout).contains("first-checkout:"));
    let index = dir.join("state/leon/events.sqlite3");
    assert_eq!(fs::metadata(index).unwrap().permissions().mode() & 0o077, 0);
    // Explicit paths must work without creating any settings.
    let unused = dir.join("unused");
    let explicit = leon
        .env("XDG_CONFIG_HOME", &unused)
        .arg(repo)
        .output()
        .unwrap();
    assert!(explicit.status.success(), "{explicit:?}");
    assert!(!unused.exists(), "unexpected settings write");
    fs::remove_dir_all(dir).unwrap();
}

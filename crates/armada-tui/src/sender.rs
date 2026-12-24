//! The app that notifications come from on macOS.
//!
//! macOS shows the icon of whichever app sends a notification, and offers no
//! way to choose another. A command line program is no app, and borrowing
//! `osascript` means borrowing Script Editor's icon and its settings. So
//! Armada has a tiny app that does nothing else, put together on this machine
//! from tools that come with the system.

use std::io::{Error, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SCRIPT: &str = include_str!("../assets/notifier.applescript");
const PLIST: &str = include_str!("../assets/notifier.plist");
const ICON: &[u8] = include_bytes!("../assets/icon.icns");

/// Where the script is kept inside the app, to tell an older one by.
const SOURCE: &str = "Contents/Resources/notifier.applescript";

/// The app in `dir`, made first if it is missing or not this version's.
pub fn app(dir: &Path) -> Result<PathBuf> {
    let app = dir.join("Armada.app");
    if is_current(&app) {
        return Ok(app);
    }
    std::fs::create_dir_all(dir)?;
    // Made beside it, so that another cockpit never finds half of one.
    let work = dir.join(format!("notifier-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let made = make(&work).and_then(|new| {
        if app.exists() {
            std::fs::remove_dir_all(&app)?;
        }
        std::fs::rename(new, &app)
    });
    let _ = std::fs::remove_dir_all(&work);
    // Another cockpit may have been first.
    if made.is_err() && is_current(&app) {
        return Ok(app);
    }
    made.map(|()| app)
}

fn is_current(app: &Path) -> bool {
    let holds = |file: &str, content: &[u8]| {
        std::fs::read(app.join(file)).is_ok_and(|found| found == content)
    };
    holds(SOURCE, SCRIPT.as_bytes())
        && holds("Contents/Info.plist", PLIST.as_bytes())
        && holds("Contents/Resources/applet.icns", ICON)
}

fn make(work: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(work)?;
    let script = work.join("notifier.applescript");
    std::fs::write(&script, SCRIPT)?;
    let app = work.join("Armada.app");
    run(Command::new("/usr/bin/osacompile")
        .arg("-o")
        .arg(&app)
        .arg(&script))?;

    std::fs::write(app.join(SOURCE), SCRIPT)?;
    std::fs::write(app.join("Contents/Info.plist"), PLIST)?;
    std::fs::write(app.join("Contents/Resources/applet.icns"), ICON)?;
    // Holds the stock icon, which would be preferred.
    let _ = std::fs::remove_file(app.join("Contents/Resources/Assets.car"));
    // All of which broke the seal that it came with. This one names nobody: it
    // only has to be whole, as it never leaves the machine.
    run(Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app))?;
    Ok(app)
}

/// Have the app show three lines of text, passed as arguments.
pub fn show(app: &Path, lines: [&str; 3]) -> Result<()> {
    // Without `-n`, one still showing the last message would swallow this one.
    run(Command::new("/usr/bin/open")
        .args(["-g", "-n"])
        .arg(app)
        .arg("--args")
        .args(lines))
}

fn run(command: &mut Command) -> Result<()> {
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        let program = command.get_program().to_string_lossy();
        Err(Error::other(format!("{program}: {status}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_is_made_once_whole_and_again_when_outdated() {
        let dir = std::env::temp_dir().join(format!("armada-sender-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let made = app(&dir).unwrap();
        assert!(is_current(&made));
        let seal = |app: &Path| run(Command::new("/usr/bin/codesign").arg("--verify").arg(app));
        seal(&made).unwrap();

        // Something that only survives if it is left alone.
        let mark = made.join("mark");
        std::fs::write(&mark, "").unwrap();
        app(&dir).unwrap();
        assert!(mark.exists());

        std::fs::write(made.join(SOURCE), "beep").unwrap();
        app(&dir).unwrap();
        assert!(!mark.exists());
        assert!(is_current(&made));
        seal(&made).unwrap();
        // Nothing else is left lying about.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

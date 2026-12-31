//! `ashd-fm --dbus-service`: owns `org.freedesktop.FileManager1` on the session bus so that
//! "Show in folder" / "Open containing folder" in browsers, chat apps etc. opens ashd-fm with
//! the item under the cursor. D-Bus-activated through the service file in packaging/.
//!
//! The windows are opened through `ashd fm`, like the dock and the launcher do: it passes the
//! theme set in the shell and starts the ashd-fm of the current system. The service itself lives
//! as long as the session, so its own executable may be an older version. Without ashd it is
//! that executable, in the default theme.

use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::{Child, Command},
};

use zbus::{blocking::connection, interface};

use crate::fs_model::path_from_arg;

struct FileManager1;

/// `<ashd> fm -- <args> <path>`; `<own> <args> <path>` when there is no `ashd`.
fn spawn(ashd: &OsStr, own: &Path, args: &[&str], path: &Path) -> io::Result<Child> {
    match Command::new(ashd).args(["fm", "--"]).args(args).arg(path).spawn() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Command::new(own).args(args).arg(path).spawn(),
        result => result,
    }
}

fn launch(args: &[&str], path: &Path) {
    let Ok(exe) = std::env::current_exe() else { return };
    match spawn(OsStr::new("ashd"), &exe, args, path) {
        // Reap the child in a thread so finished windows do not linger as zombies.
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => eprintln!("ashd-fm: cannot open {}: {err}", path.display()),
    }
}

#[interface(name = "org.freedesktop.FileManager1")]
impl FileManager1 {
    fn show_items(&self, uris: Vec<String>, _startup_id: &str) {
        // One window per distinct parent folder, cursor on the (first) item in it.
        let mut seen = Vec::new();
        for path in uris.iter().map(|u| path_from_arg(u)) {
            let parent = path.parent().map(PathBuf::from);
            if !seen.contains(&parent) {
                seen.push(parent);
                launch(&["--select"], &path);
            }
        }
    }

    fn show_folders(&self, uris: Vec<String>, _startup_id: &str) {
        for path in uris.iter().map(|u| path_from_arg(u)) {
            launch(&[], &path);
        }
    }

    fn show_item_properties(&self, uris: Vec<String>, startup_id: &str) {
        self.show_items(uris, startup_id);
    }
}

pub fn run() -> zbus::Result<()> {
    let _connection = connection::Builder::session()?
        .name("org.freedesktop.FileManager1")?
        .serve_at("/org/freedesktop/FileManager1", FileManager1)?
        .build()?;
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _};

    use super::*;

    /// A program that writes its name and arguments, one per line, to `<dir>/log`.
    fn program(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let log = dir.join("log");
        fs::write(&path, format!("#!/bin/sh\nprintf '%s\\n' {name} \"$@\" > '{}'\n", log.display())).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn started(dir: &Path, ashd: &Path) -> Vec<String> {
        let own = program(dir, "own");
        assert!(spawn(ashd.as_os_str(), &own, &["--select"], Path::new("/a b/c.zip")).unwrap().wait().unwrap().success());
        fs::read_to_string(dir.join("log")).unwrap().lines().map(str::to_owned).collect()
    }

    #[test]
    fn windows_open_through_ashd_or_else_directly() {
        let dir = std::env::temp_dir().join(format!("ashd-fm-dbus-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let ashd = program(&dir, "ashd");
        assert_eq!(started(&dir, &ashd), ["ashd", "fm", "--", "--select", "/a b/c.zip"]);
        assert_eq!(started(&dir, &dir.join("missing")), ["own", "--select", "/a b/c.zip"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}

//! Starts the app when the user signs in. Needs no administrator rights.

use std::{
    env,
    path::{Path, PathBuf},
};

use anyhow::Result;

use crate::settings_file::default_path;

pub use platform::is_enabled;

pub fn set_enabled(enabled: bool, config: &Path) -> Result<()> {
    if enabled {
        platform::enable(&command(&program()?, config))
    } else {
        platform::disable()
    }
}

/// What to start. An AppImage runs from a folder that is gone after it exits, and names its file.
fn program() -> Result<PathBuf> {
    let program = env::current_exe()?;
    match (env::var_os("APPDIR"), env::var_os("APPIMAGE")) {
        (Some(folder), Some(file)) if program.starts_with(&folder) => Ok(file.into()),
        _ => Ok(program),
    }
}

/// The program and its arguments. The settings file is only named if it isn't the usual one.
fn command(program: &Path, config: &Path) -> Vec<String> {
    let mut command = vec![program.display().to_string(), "--background".into()];
    if default_path().as_deref() != Some(config) {
        command.extend(["--config".into(), config.display().to_string()]);
    }
    command
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::io::{self, ErrorKind};
    use winreg::{enums::*, RegKey};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where Windows notes what was switched off in its own startup settings.
    const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const NAME: &str = "DLNA Proxy";

    pub fn is_enabled() -> bool {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let listed = user.open_subkey(RUN).and_then(|key| key.get_value::<String, _>(NAME)).is_ok();
        // An odd first byte means switched off
        let switched_off = user
            .open_subkey(APPROVED)
            .and_then(|key| key.get_raw_value(NAME))
            .is_ok_and(|value| value.bytes.first().is_some_and(|first| first % 2 == 1));
        listed && !switched_off
    }

    pub fn enable(command: &[String]) -> Result<()> {
        // Windows paths can't contain quotes, and neither option ends in a backslash
        let line = command.iter().map(|part| match part.contains(' ') {
            true => format!("\"{part}\""),
            false => part.clone(),
        });
        let line = line.collect::<Vec<_>>().join(" ");

        let user = RegKey::predef(HKEY_CURRENT_USER);
        user.create_subkey(RUN)?.0.set_value(NAME, &line)?;
        forget(&user, APPROVED)
    }

    pub fn disable() -> Result<()> {
        forget(&RegKey::predef(HKEY_CURRENT_USER), RUN)
    }

    fn forget(user: &RegKey, key: &str) -> Result<()> {
        let result: io::Result<()> =
            user.open_subkey_with_flags(key, KEY_SET_VALUE).and_then(|key| key.delete_value(NAME));
        match result {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::*;
    use crate::settings_file::config_home;
    use std::{fs, io::ErrorKind, path::PathBuf};

    fn path() -> Option<PathBuf> {
        config_home().map(|folder| folder.join("autostart/dlna-proxy-tray.desktop"))
    }

    pub fn is_enabled() -> bool {
        path()
            .and_then(|path| fs::read_to_string(path).ok())
            // How desktops switch an entry off without removing it
            .is_some_and(|entry| !entry.lines().any(|line| line.trim() == "Hidden=true"))
    }

    pub fn enable(command: &[String]) -> Result<()> {
        let path = path().ok_or_else(|| anyhow::anyhow!("Could not find your settings folder"))?;
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        Ok(fs::write(path, entry(command))?)
    }

    pub fn disable() -> Result<()> {
        match path().map(fs::remove_file) {
            Some(Err(e)) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub(super) fn entry(command: &[String]) -> String {
        // Quoting rules of the Desktop Entry Specification: once for Exec, once for the file
        let quote = |part: &String| {
            let mut quoted = String::from("\"");
            for c in part.chars() {
                match c {
                    '"' | '`' | '$' => quoted.extend(["\\\\", &c.to_string()]),
                    '\\' => quoted.push_str("\\\\\\\\"),
                    '%' => quoted.push_str("%%"),
                    _ => quoted.push(c),
                }
            }
            quoted + "\""
        };
        let line = command.iter().map(quote).collect::<Vec<_>>().join(" ");
        format!("[Desktop Entry]\nType=Application\nName=DLNA Proxy\nIcon=dlna-proxy\nExec={line}\nTerminal=false\n")
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn is_enabled() -> bool {
        false
    }

    pub fn enable(_command: &[String]) -> Result<()> {
        anyhow::bail!("Not supported on macOS yet. Add the app under Login Items in System Settings.")
    }

    pub fn disable() -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_settings_file_only_if_needed() {
        let program = Path::new("/opt/app");
        assert_eq!(command(program, &default_path().unwrap()), ["/opt/app", "--background"]);
        assert_eq!(
            command(program, Path::new("/other.toml")),
            ["/opt/app", "--background", "--config", "/other.toml"]
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn quotes_the_command() {
        let entry = platform::entry(&["/opt/my apps/100%/a$b".into(), "--background".into()]);
        assert!(entry.contains("\nExec=\"/opt/my apps/100%%/a\\\\$b\" \"--background\"\n"), "{entry}");
    }
}

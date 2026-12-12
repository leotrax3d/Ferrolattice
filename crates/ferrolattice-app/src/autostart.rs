//! Register only after an explicit preference change, never during a test
//! or on ordinary startup. The portal may wait for a user decision.
use anyhow::Context as _;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Registers (`enabled`) or removes the automatic start. With `minimized` the
/// app starts hidden in the tray.
pub fn change(enabled: bool, minimized: bool) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let executable = exe.to_str().context("non-Unicode executable path")?;
    register(executable, enabled, minimized)
}

#[cfg(windows)]
fn register(executable: &str, enabled: bool, minimized: bool) -> anyhow::Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        let flag = if minimized { " --minimized" } else { "" };
        key.set_value("Ferrolattice", &format!(r#""{executable}"{flag}"#))?;
    } else if let Err(error) = key.delete_value("Ferrolattice")
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn register(executable: &str, enabled: bool, minimized: bool) -> anyhow::Result<()> {
    if Path::new("/.flatpak-info").exists() {
        use ashpd::desktop::background::Background;
        let request = Background::request()
            .auto_start(enabled)
            .command(if minimized {
                vec![executable, "--minimized"]
            } else {
                vec![executable]
            });
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(request.send())?
            .response()?;
        anyhow::ensure!(
            result.auto_start() == enabled,
            "portal denied autostart change"
        );
        return Ok(());
    }
    let base = directories::BaseDirs::new().context("no configuration directory")?;
    let appimage = std::env::var("APPIMAGE")
        .ok()
        .filter(|s| Path::new(s).is_absolute());
    desktop_file(
        base.config_dir(),
        appimage.as_deref().unwrap_or(executable),
        enabled,
        minimized,
    )
}

#[cfg(target_os = "linux")]
fn desktop_file(
    config: &Path,
    executable: &str,
    enabled: bool,
    minimized: bool,
) -> anyhow::Result<()> {
    use std::{
        fs,
        io::{ErrorKind, Write as _},
    };
    let dir = config.join("autostart");
    let path = dir.join("io.github.leotrax3d.Ferrolattice.desktop");
    if !enabled {
        return match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    anyhow::ensure!(
        Path::new(executable).is_absolute() && !executable.contains(char::is_control),
        "invalid executable path"
    );
    // Exec arguments have a quoting layer, then desktop-entry string escaping.
    let mut arg = String::new();
    for c in executable.chars() {
        match c {
            '%' => arg.push('%'),
            '\\' | '"' | '$' | '`' => arg.push('\\'),
            _ => (),
        }
        arg.push(c);
    }
    let arg = arg.replace('\\', "\\\\");
    fs::create_dir_all(&dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    let flag = if minimized { " --minimized" } else { "" };
    writeln!(
        tmp,
        "[Desktop Entry]\nType=Application\nName=Ferrolattice\nExec=\"{arg}\"{flag}\nIcon=io.github.leotrax3d.Ferrolattice\nStartupWMClass=io.github.leotrax3d.Ferrolattice\nTerminal=false"
    )?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_round_trip() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir
            .path()
            .join("autostart/io.github.leotrax3d.Ferrolattice.desktop");
        desktop_file(dir.path(), "/opt/Chat %u/$app", true, true)?;
        let data = std::fs::read_to_string(&path)?;
        assert!(data.contains(r#"Exec="/opt/Chat %%u/\\$app" --minimized"#));
        assert!(desktop_file(dir.path(), "/bad\nExec=other", true, true).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, data);
        desktop_file(dir.path(), "/unused", false, true)?;
        desktop_file(dir.path(), "/unused", false, true)?;
        assert!(!path.exists());
        Ok(())
    }
}

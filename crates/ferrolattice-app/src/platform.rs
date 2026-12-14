//! Things that differ between Linux and Windows: opening files, file dialogs
//! and the clipboard. Files open through the system's own tools.

use std::path::Path;
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
#[cfg(not(target_os = "android"))]
use std::process::Command;
#[cfg(not(any(windows, target_os = "android")))]
use std::process::Stdio;

/// File types that run code when "opened" (programs, scripts, shortcuts,
/// installers, disk images that auto-mount). Received files of these types
/// are only shown in the file manager, never opened with one click.
#[cfg(any(test, not(target_os = "android")))]
const RISKY_EXTENSIONS: &str = "\
    ade adp app appimage application appref-ms appx appxbundle bat bin cab chm cmd com cpl \
    crx deb desktop diagcab dll dmg docm exe flatpakref gadget hta inf ins iso img isp jar \
    jnlp js jse ksh library-ms lnk mde msc msh msi msix msixbundle msp mst pif pl ps1 ps1xml \
    ps2 psc1 psm1 py pyw rb reg rpm run scf scr sct search-ms settingcontent-ms sh shb shs \
    snap sys url vb vbe vbs vhd vhdx website ws wsc wsf wsh xbap xlsm xll zsh";

#[cfg(any(test, not(target_os = "android")))]
fn is_risky(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        RISKY_EXTENSIONS
            .split_whitespace()
            .any(|r| r.eq_ignore_ascii_case(e))
    })
}

/// Opens a received or downloaded file with the program the system has
/// chosen for it. Files that could run code are shown in the file manager
/// instead, so a click on an attachment never starts a program.
#[cfg(not(target_os = "android"))]
pub fn open_path(path: &Path) {
    if is_risky(path) {
        tracing::info!("not opening a file type that can run code; showing it instead");
        show_in_folder(path);
        return;
    }
    #[cfg(windows)]
    let result = Command::new("explorer").arg(path).spawn();
    #[cfg(not(windows))]
    let result = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Err(error) = result {
        tracing::warn!(%error, "could not open a file");
    }
}

/// Opens an `http(s)` link in the browser; other schemes are ignored. The
/// link is parsed and re-serialised first, so the browser gets a
/// well-formed, percent-encoded URL and never an argument or a local path.
pub fn open_url(link: &str) {
    let Ok(url) = url::Url::parse(link.trim()) else {
        return;
    };
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return;
    }
    if let Err(error) = webbrowser::open(url.as_str()) {
        tracing::warn!(%error, "could not open a link");
    }
}

/// Shows a file in the file manager (selected, where the platform can).
#[cfg(not(target_os = "android"))]
pub fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    let result = Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
    #[cfg(not(windows))]
    let result = {
        // The folder is enough: `xdg-open` has no "select this file".
        let folder = path.parent().unwrap_or(path);
        Command::new("xdg-open")
            .arg(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    if let Err(error) = result {
        tracing::warn!(%error, "could not open the folder");
    }
}

/// Files the user picks (blocking: call from a helper thread).
#[cfg(not(target_os = "android"))]
pub fn pick_files() -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Ferrolattice")
        .pick_files()
        .unwrap_or_default()
}

/// A place to save `name` (blocking: call from a helper thread).
#[cfg(not(target_os = "android"))]
pub fn pick_save_path(name: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Ferrolattice")
        .set_file_name(name)
        .save_file()
}

/// What the clipboard holds that can be sent: files (copied in a file manager)
/// or a picture (screenshot, copied image). A picture is written to a PNG in
/// the app's private temp folder. `None` if there is only text or nothing.
#[cfg(not(target_os = "android"))]
pub fn clipboard_files(
    clipboard: &mut arboard::Clipboard,
    paste_dir: &mut Option<tempfile::TempDir>,
) -> Option<Vec<PathBuf>> {
    if let Ok(files) = clipboard.get().file_list()
        && !files.is_empty()
    {
        return Some(files);
    }
    let picture = clipboard.get_image().ok()?;
    let buffer = image::RgbaImage::from_raw(
        u32::try_from(picture.width).ok()?,
        u32::try_from(picture.height).ok()?,
        picture.bytes.into_owned(),
    )?;
    if paste_dir.is_none() {
        *paste_dir = tempfile::Builder::new()
            .prefix("ferrolattice-")
            .tempdir()
            .ok();
    }
    let mut file = tempfile::Builder::new()
        .prefix("image-")
        .suffix(".png")
        .tempfile_in(paste_dir.as_ref()?.path())
        .ok()?;
    buffer
        .write_to(file.as_file_mut(), image::ImageFormat::Png)
        .ok()?;
    let (_, path) = file.keep().ok()?;
    Some(vec![path])
}

/// A small preview of a picture file (at most `max` px), or `None` if it is
/// not a picture. Blocking: call from a helper thread.
pub fn preview(path: &Path, max: u32) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    let picture = image::open(path).ok()?.thumbnail(max, max).to_rgba8();
    Some(slint::SharedPixelBuffer::clone_from_slice(
        picture.as_raw(),
        picture.width(),
        picture.height(),
    ))
}

/// The user asked for less motion: `FERROLATTICE_REDUCE_MOTION=1`, or the
/// desktop's animation setting is off (GNOME and compatible desktops).
pub fn prefers_reduced_motion() -> bool {
    if let Some(value) = std::env::var_os("FERROLATTICE_REDUCE_MOTION") {
        return value != "0" && !value.is_empty();
    }
    #[cfg(target_os = "linux")]
    {
        let output = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "enable-animations"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(output) = output {
            return String::from_utf8_lossy(&output.stdout).trim() == "false";
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_and_scripts_are_risky() {
        assert!(is_risky(Path::new("/c/files/x/Invoice.PDF.exe")));
        assert!(is_risky(Path::new("/c/files/x/run.desktop")));
        assert!(is_risky(Path::new("/c/files/x/setup.msi")));
        assert!(!is_risky(Path::new("/c/files/x/report.pdf")));
        assert!(!is_risky(Path::new("/c/files/x/clip.mp4")));
        assert!(!is_risky(Path::new("/c/files/x/README")));
    }
}

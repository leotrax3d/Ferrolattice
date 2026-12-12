//! Things that differ between Linux and Windows: opening files, file dialogs
//! and the clipboard. Files open through the system's own tools.

#[cfg(not(windows))]
use std::process::Stdio;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// Opens a file with the program the system has chosen for it.
pub fn open_path(path: &Path) {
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

/// Shows a file in the file manager (selected, where the platform can).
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
pub fn pick_files() -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Ferrolattice")
        .pick_files()
        .unwrap_or_default()
}

/// A place to save `name` (blocking: call from a helper thread).
pub fn pick_save_path(name: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Ferrolattice")
        .set_file_name(name)
        .save_file()
}

/// What the clipboard holds that can be sent: files (copied in a file manager)
/// or a picture (screenshot, copied image). A picture is written to a PNG in
/// the app's private temp folder. `None` if there is only text or nothing.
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

//! Own Matrix profile. Re-encode local pictures before uploading so the
//! original file, metadata and pixels outside the crop stay on this device.
use std::path::Path;

use matrix_sdk::Client;

use crate::{
    CoreError, Event, ProfileAction, Text, UserError, avatars::Avatars, backend::EventSink,
};

pub(crate) async fn run(
    client: Client,
    avatars: Avatars,
    events: EventSink,
    action: ProfileAction,
) {
    let result = update(&client, action).await;
    if let Ok((_, Some(url))) = &result
        && let Some(path) = avatars.get(url).await
    {
        events.emit(Event::AvatarLoaded {
            mxc_uri: url.clone(),
            path,
        });
    }
    events.emit(Event::OwnProfile(result.map_err(|e| e.user_error())));
}

async fn update(
    client: &Client,
    action: ProfileAction,
) -> Result<(Option<Text>, Option<String>), CoreError> {
    let account = client.account();
    match action {
        ProfileAction::Load => {}
        ProfileAction::Rename(name) => {
            let name = name.as_str().trim();
            if name.is_empty() || name.chars().any(char::is_control) {
                return Err(UserError::Unknown.into());
            }
            account.set_display_name(Some(name)).await?;
        }
        ProfileAction::Picture(path) => {
            let data = tokio::task::spawn_blocking(move || picture(&path))
                .await
                .map_err(|_| UserError::FileUnreadable)??;
            account.upload_avatar(&mime::IMAGE_PNG, data).await?;
        }
        ProfileAction::RemovePicture => account.set_avatar_url(None).await?,
    }
    let profile = account.fetch_user_profile().await?;
    let field = |key: &str| {
        profile
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    };
    Ok((
        field("displayname").map(Text::new),
        field("avatar_url").map(str::to_owned),
    ))
}

fn picture(path: &Path) -> Result<Vec<u8>, CoreError> {
    let bad = UserError::FileUnreadable;
    let file = std::fs::File::open(path).map_err(|_| bad)?;
    let meta = file.metadata().map_err(|_| bad)?;
    if !meta.is_file() || meta.len() > crate::media::MAX_UPLOAD_BYTES {
        return Err(bad.into());
    }
    let mut reader = image::ImageReader::new(std::io::BufReader::new(file))
        .with_guessed_format()
        .map_err(|_| bad)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let source = reader.decode().map_err(|_| bad)?;
    let side = source.width().min(source.height());
    let crop = source.crop_imm(
        (source.width() - side) / 2,
        (source.height() - side) / 2,
        side,
        side,
    );
    let small = if side > 512 {
        crop.thumbnail(512, 512)
    } else {
        crop
    };
    let mut out = std::io::Cursor::new(Vec::new());
    small
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|_| bad)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picture_is_square_and_bounded() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input.png");
        image::RgbImage::new(900, 600).save(&path)?;
        let decoded = image::load_from_memory(&picture(&path)?)?;
        assert_eq!((decoded.width(), decoded.height()), (512, 512));
        std::fs::write(&path, b"invalid")?;
        assert!(picture(&path).is_err());
        Ok(())
    }
}

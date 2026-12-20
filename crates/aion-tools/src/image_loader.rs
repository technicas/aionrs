//! Shared local image loading for `ViewImage` and `Read` (REQ-047).
//!
//! Validates the extension, file type, 20 MB size limit, and magic bytes, then
//! encodes the image as a base64 `data:` URL ready for `ContentBlock::Image`.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use aion_types::message::{ImageUrl, extension_to_image_media_type};

/// Maximum accepted image file size (20 MB).
pub(crate) const MAX_IMAGE_SIZE_BYTES: u64 = 20 * 1024 * 1024;

/// Detect the media type of image bytes from their magic prefix.
pub(crate) fn detect_image_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Whether `path` has a supported image extension (jpg/jpeg/png/gif/webp).
pub(crate) fn is_supported_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .and_then(extension_to_image_media_type)
        .is_some()
}

/// Load and validate an image from an absolute local path.
///
/// Returns the base64 data URL plus the raw byte length.
pub(crate) async fn load_image_data_url(path: &Path) -> Result<(ImageUrl, u64), String> {
    if !path.is_absolute() {
        return Err("file_path must be an absolute path".to_owned());
    }

    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or_else(|| "Image path must have a supported extension".to_owned())?;
    let mime_type =
        extension_to_image_media_type(extension).ok_or_else(|| format!("Unsupported image extension: {extension}"))?;

    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("Failed to read image metadata: {error}"))?;
    if !metadata.is_file() {
        return Err("Image path is not a regular file".to_owned());
    }
    if metadata.len() > MAX_IMAGE_SIZE_BYTES {
        return Err(format!("Image exceeds the {} byte size limit", MAX_IMAGE_SIZE_BYTES));
    }

    let bytes = tokio::fs::read(path)
        .await
        .map_err(|error| format!("Failed to read image: {error}"))?;
    if bytes.len() as u64 > MAX_IMAGE_SIZE_BYTES {
        return Err(format!("Image exceeds the {} byte size limit", MAX_IMAGE_SIZE_BYTES));
    }
    let detected_mime_type = detect_image_media_type(&bytes)
        .ok_or_else(|| "File content is not a supported JPEG, PNG, GIF, or WebP image".to_owned())?;
    if detected_mime_type != mime_type {
        return Err(format!(
            "Image content type {detected_mime_type} does not match extension type {mime_type}"
        ));
    }

    let image_url = ImageUrl {
        url: format!("data:{detected_mime_type};base64,{}", STANDARD.encode(&bytes)),
    };
    image_url
        .validate()
        .map_err(|error| format!("Failed to prepare image input: {error}"))?;
    Ok((image_url, bytes.len() as u64))
}

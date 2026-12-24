//! `media` items split out of `engine_bridge.rs`.

use super::*;

pub(super) const THUMBNAIL_VARIANTS_FOR_UPLOAD: [ThumbnailUploadVariant; 2] =
    [ThumbnailUploadVariant::Medium, ThumbnailUploadVariant::Large];

pub(super) const MEDIUM_ENCRYPTED_THUMBNAIL_MAX_BYTES: usize = 128 * 1024;

pub(super) const LARGE_ENCRYPTED_THUMBNAIL_MAX_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThumbnailUploadVariant {
    Medium,
    Large,
}

impl ThumbnailUploadVariant {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    pub(super) fn config(self) -> beebeeb_core::thumbnail::ThumbnailConfig {
        match self {
            Self::Medium => beebeeb_core::thumbnail::ThumbnailConfig::medium(),
            Self::Large => beebeeb_core::thumbnail::ThumbnailConfig::large(),
        }
    }

    pub(super) fn encrypted_max_bytes(self) -> usize {
        match self {
            Self::Medium => MEDIUM_ENCRYPTED_THUMBNAIL_MAX_BYTES,
            Self::Large => LARGE_ENCRYPTED_THUMBNAIL_MAX_BYTES,
        }
    }
}

#[derive(Debug)]
pub(super) struct ThumbnailSource {
    pub(super) rgba: Zeroizing<Vec<u8>>,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// Which decoder makes the thumbnail source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MediaKind {
    Image,
    Video,
}

impl MediaKind {
    pub(super) fn from_mime(mime_type: Option<&str>) -> Self {
        match mime_type {
            Some(mime) if mime.starts_with("video/") => MediaKind::Video,
            _ => MediaKind::Image,
        }
    }
}

/// Why a thumbnail or a thumbnail-carried base64 value could not be
/// built. Each variant spells the step's text exactly as the `anyhow!` it replaces
/// did, so a log line that carried the failure reads the same.
#[derive(Debug)]
pub enum MediaError {
    EncryptThumbnail {
        variant: &'static str,
        detail: String,
    },
    /// Opening or reading the file the image comes from.
    Io(std::io::Error),
    DecodeImage(image::ImageError),
    NoVideoFrame,
    ZeroDimensions,
    Base64 {
        label: String,
        detail: String,
    },
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::EncryptThumbnail { variant, detail } => {
                write!(f, "encrypt thumbnail {variant}: {detail}")
            }
            MediaError::Io(error) => error.fmt(f),
            MediaError::DecodeImage(error) => write!(f, "decode image for thumbnail: {error}"),
            MediaError::NoVideoFrame => f.write_str("video thumbnail extraction failed"),
            MediaError::ZeroDimensions => f.write_str("thumbnail source has zero dimensions"),
            MediaError::Base64 { label, detail } => {
                write!(f, "{label} is not valid standard base64: {detail}")
            }
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MediaError::Io(error) => Some(error),
            MediaError::DecodeImage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MediaError {
    fn from(error: std::io::Error) -> Self {
        MediaError::Io(error)
    }
}

#[derive(Debug)]
pub(super) struct PreparedThumbnailUpload {
    pub(super) variant: ThumbnailUploadVariant,
    pub(super) encrypted: Zeroizing<Vec<u8>>,
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn prepare_thumbnail_uploads_for_plaintext_media(
    payload_path: &Path,
    mime_type: Option<&str>,
    file_key: &beebeeb_core::kdf::FileKey,
) -> Result<Vec<PreparedThumbnailUpload>, MediaError> {
    prepare_thumbnail_uploads_with_pin(
        payload_path,
        mime_type,
        file_key,
        beebeeb_core::chunk_stream::ExpectedChunkFormat::Unrecorded,
    )
}

pub(super) fn prepare_thumbnail_uploads_with_pin(
    payload_path: &Path,
    mime_type: Option<&str>,
    file_key: &beebeeb_core::kdf::FileKey,
    pin: beebeeb_core::chunk_stream::ExpectedChunkFormat,
) -> Result<Vec<PreparedThumbnailUpload>, MediaError> {
    if !beebeeb_core::media::is_media(mime_type) {
        return Ok(Vec::new());
    }

    let source = decode_thumbnail_source(payload_path, mime_type)?;

    let mut uploads = Vec::new();
    for variant in THUMBNAIL_VARIANTS_FOR_UPLOAD {
        let config = variant.config();
        let output =
            match beebeeb_core::thumbnail::generate_thumbnail(&source.rgba, source.width, source.height, &config) {
                Ok(output) => output,
                Err(e) => {
                    tracing::warn!(
                        variant = variant.label(),
                        error = %e,
                        "thumbnail generation skipped for variant"
                    );
                    continue;
                }
            };
        let plaintext = Zeroizing::new(output.data);
        // The legacy sealer is the format this path still writes; the new-item sealers are a later migration.
        #[allow(deprecated)]
        let encrypted = Zeroizing::new(
            beebeeb_core::encrypt::encrypt_thumbnail_for(file_key, &plaintext, pin).map_err(|e| {
                MediaError::EncryptThumbnail {
                    variant: variant.label(),
                    detail: e.to_string(),
                }
            })?,
        );
        if encrypted.len() > variant.encrypted_max_bytes() {
            tracing::warn!(
                variant = variant.label(),
                bytes = encrypted.len(),
                max_bytes = variant.encrypted_max_bytes(),
                "thumbnail generation skipped because encrypted payload is too large"
            );
            continue;
        }
        uploads.push(PreparedThumbnailUpload { variant, encrypted });
    }

    Ok(uploads)
}

pub(super) fn decode_thumbnail_source(
    payload_path: &Path,
    mime_type: Option<&str>,
) -> Result<ThumbnailSource, MediaError> {
    match MediaKind::from_mime(mime_type) {
        MediaKind::Video => decode_video_thumbnail_source(payload_path),
        MediaKind::Image => decode_image_thumbnail_source(payload_path),
    }
}

pub(super) fn decode_image_thumbnail_source(payload_path: &Path) -> Result<ThumbnailSource, MediaError> {
    let image = image::ImageReader::open(payload_path)?
        .with_guessed_format()?
        .decode()
        .map_err(MediaError::DecodeImage)?;
    dynamic_image_to_thumbnail_source(image)
}

/// A video's thumbnail source: the first frame from the app's confined media helper (`video_frame_source`). No
/// helper, or one that refuses, is [`MediaError::NoVideoFrame`]: the file keeps its type icon. No program is started.
pub(super) fn decode_video_thumbnail_source(payload_path: &Path) -> Result<ThumbnailSource, MediaError> {
    video_source_from(crate::video_frame_source::first_frame(payload_path))
}

pub(super) fn video_source_from(
    frame: Result<crate::video_frame_source::Frame, crate::video_frame_source::Refused>,
) -> Result<ThumbnailSource, MediaError> {
    let frame = frame.map_err(|_| MediaError::NoVideoFrame)?;
    Ok(ThumbnailSource {
        rgba: frame.rgba,
        width: frame.width,
        height: frame.height,
    })
}

pub(super) fn dynamic_image_to_thumbnail_source(image: image::DynamicImage) -> Result<ThumbnailSource, MediaError> {
    let rgba = image.into_rgba8();
    let width = rgba.width();
    let height = rgba.height();
    if width == 0 || height == 0 {
        return Err(MediaError::ZeroDimensions);
    }
    Ok(ThumbnailSource {
        rgba: Zeroizing::new(rgba.into_raw()),
        width,
        height,
    })
}

#[cfg(target_os = "linux")]
pub(super) fn linux_thumbnail_source_path_for_entry(
    identity: &'static crate::identity::EngineIdentity,
    entry: &FileEntry,
) -> Option<PathBuf> {
    let sync_root = crate::config::DesktopConfig::load_for(identity).ok()?.sync_root?;
    crate::linux_thumbnail::source_path_under_sync_root(&sync_root, &entry.path)
}

pub(super) fn decode_standard_b64(label: &str, value: &str) -> Result<Vec<u8>, MediaError> {
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|e| MediaError::Base64 {
            label: label.to_string(),
            detail: e.to_string(),
        })
}

//! Record image attachment service shared by Desktop adapters and future Agent tools.
//!
//! Image bytes stay in the canonical `files/` directory. SQLite stores only
//! metadata and portable relative locators. Large images and TIFF files get a
//! bounded PNG preview; the original is never rewritten.

use image::{ImageFormat, ImageReader};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
};

use crate::record_service::{RecordAttachment, RecordServiceError};

// floor(sqrt(8 MiB / 4 bytes per RGBA8 pixel)); half the former 2048² budget.
const PREVIEW_MAX_EDGE: u32 = 1_448;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InsertRecordImageRequest {
    pub id: String,
    pub record_id: String,
    pub source_path: String,
    pub rendered_content: String,
    pub change_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordFileSource {
    pub id: String,
    pub source_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InsertRecordFilesRequest {
    pub record_id: String,
    pub files: Vec<RecordFileSource>,
    pub rendered_content: String,
    pub change_id: String,
    pub created_at: String,
    #[serde(default)]
    pub archive_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRecordAttachmentRequest {
    pub record_id: String,
    pub attachment_id: String,
    pub change_id: String,
    pub changed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRecordAttachmentResult {
    pub removed_body_reference: bool,
    pub deleted_raw_measurements: usize,
    pub deleted_analyses: usize,
    pub cleanup_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshRecordAttachmentRequest {
    pub record_id: String,
    pub attachment_id: String,
    pub change_id: String,
    pub changed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshRecordAttachmentResult {
    pub changed: bool,
    pub attachment: RecordAttachment,
}

#[derive(Debug)]
pub struct AttachmentBytes {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

fn image_details(format: ImageFormat) -> Option<(&'static str, &'static str)> {
    match format {
        ImageFormat::Png => Some(("png", "image/png")),
        ImageFormat::Jpeg => Some(("jpg", "image/jpeg")),
        ImageFormat::WebP => Some(("webp", "image/webp")),
        ImageFormat::Tiff => Some(("tif", "image/tiff")),
        _ => None,
    }
}

fn sha256_file(path: &Path) -> Result<String, RecordServiceError> {
    let mut file =
        File::open(path).map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn mime_type_for_file(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("pdf") => "application/pdf",
        Some("csv") => "text/csv",
        Some("txt") | Some("md") | Some("log") => "text/plain",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("xls") => "application/vnd.ms-excel",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("doc") => "application/msword",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("ppt") => "application/vnd.ms-powerpoint",
        Some("zip") => "application/zip",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("tif") | Some("tiff") => "image/tiff",
        _ => "application/octet-stream",
    }
}

fn internal_original_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("attachment.bin");
    let safe: String = file_name
        .chars()
        .map(|character| {
            if character.is_control() || matches!(character, '/' | '\\' | ':') {
                '_'
            } else {
                character
            }
        })
        .take(160)
        .collect();
    let safe = safe.trim_matches(['.', ' ']);
    if safe.is_empty() {
        "attachment.bin".into()
    } else {
        safe.into()
    }
}

fn remove_created_directory(path: &Path) {
    if path.exists() {
        let _ = fs::remove_dir_all(path);
    }
}

fn remove_attachment_references(content: &str, attachment_id: &str) -> (String, bool) {
    let mut updated = content.to_owned();
    let mut removed = false;
    for scheme in ["labflow-attachment://", "labflow-file://"] {
        let target = format!("{scheme}{attachment_id}");
        while let Some(target_start) = updated.find(&target) {
            let target_end = target_start + target.len();
            if updated.as_bytes().get(target_end) != Some(&b')') {
                break;
            }
            let Some(label_start) = updated[..target_start].rfind('[') else {
                break;
            };
            if !updated[label_start..target_start].ends_with("](") {
                break;
            }
            let marker_start =
                if label_start > 0 && updated.as_bytes().get(label_start - 1) == Some(&b'!') {
                    label_start - 1
                } else {
                    label_start
                };
            updated.replace_range(marker_start..=target_end, "");
            removed = true;
        }
    }
    (updated, removed)
}

fn attachment_json(attachment: &RecordAttachment) -> Result<String, RecordServiceError> {
    serde_json::to_string(attachment)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))
}

fn read_attachment(
    connection: &Connection,
    record_id: &str,
    attachment_id: &str,
) -> Result<RecordAttachment, RecordServiceError> {
    connection
        .query_row(
            "SELECT id,file_name,relative_path,mime_type,size,content_sha256,preview_relative_path,width_px,height_px FROM attachments WHERE id=?1 AND record_id=?2",
            params![attachment_id, record_id],
            |row| {
                Ok(RecordAttachment {
                    id: row.get(0)?,
                    file_name: row.get(1)?,
                    relative_path: row.get(2)?,
                    mime_type: row.get(3)?,
                    size: row.get(4)?,
                    content_sha256: row.get(5)?,
                    preview_relative_path: row.get(6)?,
                    width_px: row.get(7)?,
                    height_px: row.get(8)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| RecordServiceError::NotFound("Attachment not found.".into()))
}

pub fn insert_record_image(
    connection: &mut Connection,
    files_root: &Path,
    request: &InsertRecordImageRequest,
) -> Result<RecordAttachment, RecordServiceError> {
    if !valid_id(&request.id) || !valid_id(&request.change_id) {
        return Err(RecordServiceError::Validation(
            "Image or change id contains unsupported characters.".into(),
        ));
    }
    if request.rendered_content.trim().is_empty() {
        return Err(RecordServiceError::Validation(
            "Record body cannot be empty.".into(),
        ));
    }
    let expected_reference = format!("labflow-attachment://{}", request.id);
    if !request.rendered_content.contains(&expected_reference) {
        return Err(RecordServiceError::Validation(
            "Record body must contain the inserted image reference.".into(),
        ));
    }

    let current_json: String = connection
        .query_row(
            "SELECT current_data_json FROM records WHERE id=?1",
            [&request.record_id],
            |row| row.get(0),
        )
        .map_err(|_| RecordServiceError::NotFound("Record not found".into()))?;
    let mut current: Value = serde_json::from_str(&current_json)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    if !current.is_object() {
        return Err(RecordServiceError::Persistence(
            "Record data is invalid.".into(),
        ));
    }

    let source = PathBuf::from(&request.source_path);
    let metadata = fs::metadata(&source).map_err(|error| {
        RecordServiceError::Validation(format!("Image cannot be read: {error}"))
    })?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(RecordServiceError::Validation(
            "Selected image is empty or is not a file.".into(),
        ));
    }
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| RecordServiceError::Validation("Image filename is invalid.".into()))?
        .to_owned();

    let reader = ImageReader::open(&source)
        .map_err(|error| {
            RecordServiceError::Validation(format!("Image cannot be opened: {error}"))
        })?
        .with_guessed_format()
        .map_err(|error| {
            RecordServiceError::Validation(format!("Image format is invalid: {error}"))
        })?;
    let format = reader.format().and_then(image_details).ok_or_else(|| {
        RecordServiceError::Validation(
            "Supported image formats are PNG, JPEG, WebP, and TIFF.".into(),
        )
    })?;
    let (width, height) = reader.into_dimensions().map_err(|error| {
        RecordServiceError::Validation(format!("Image cannot be decoded: {error}"))
    })?;

    fs::create_dir_all(files_root)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    let directory = files_root.join(&request.id);
    fs::create_dir(&directory).map_err(|error| {
        RecordServiceError::Conflict(format!(
            "Image attachment already exists or cannot be created: {error}"
        ))
    })?;

    let original_name = format!("original.{}", format.0);
    let original_path = directory.join(&original_name);
    if let Err(error) = fs::copy(&source, &original_path) {
        remove_created_directory(&directory);
        return Err(RecordServiceError::Persistence(error.to_string()));
    }
    let relative_path = format!("files/{}/{}", request.id, original_name);

    let needs_preview =
        format.1 == "image/tiff" || width > PREVIEW_MAX_EDGE || height > PREVIEW_MAX_EDGE;
    let preview_relative_path = if needs_preview {
        let preview_path = directory.join("preview.png");
        let preview_result = (|| {
            let image = ImageReader::open(&original_path)
                .map_err(|error| error.to_string())?
                .with_guessed_format()
                .map_err(|error| error.to_string())?
                .decode()
                .map_err(|error| error.to_string())?;
            let preview = image
                .thumbnail(PREVIEW_MAX_EDGE, PREVIEW_MAX_EDGE)
                .to_rgba8();
            preview
                .save_with_format(&preview_path, ImageFormat::Png)
                .map_err(|error| error.to_string())
        })();
        if let Err(error) = preview_result {
            remove_created_directory(&directory);
            return Err(RecordServiceError::Validation(format!(
                "Image preview cannot be generated: {error}"
            )));
        }
        format!("files/{}/preview.png", request.id)
    } else {
        relative_path.clone()
    };

    let content_sha256 = match sha256_file(&original_path) {
        Ok(hash) => hash,
        Err(error) => {
            remove_created_directory(&directory);
            return Err(error);
        }
    };
    let old_content = current
        .get("renderedContent")
        .cloned()
        .unwrap_or(Value::Null);
    let new_content = json!(request.rendered_content);
    current["renderedContent"] = new_content.clone();

    let transaction_result = (|| {
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT INTO attachments (id,record_id,file_name,relative_path,mime_type,size,created_at,content_sha256,preview_relative_path,width_px,height_px) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                request.id,
                request.record_id,
                file_name,
                relative_path,
                format.1,
                metadata.len() as i64,
                request.created_at,
                content_sha256,
                preview_relative_path,
                width as i64,
                height as i64,
            ],
        )?;
        transaction.execute(
            "UPDATE records SET current_data_json=?2,updated_at=?3 WHERE id=?1",
            params![request.record_id, current.to_string(), request.created_at],
        )?;
        transaction.execute(
            "INSERT INTO record_changes (id,record_id,field_path,old_value_json,new_value_json,actor_id,changed_at) VALUES (?1,?2,'renderedContent',?3,?4,'local_user',?5)",
            params![
                request.change_id,
                request.record_id,
                old_content.to_string(),
                new_content.to_string(),
                request.created_at,
            ],
        )?;
        transaction.commit()?;
        Ok::<(), RecordServiceError>(())
    })();
    if let Err(error) = transaction_result {
        remove_created_directory(&directory);
        return Err(error);
    }

    Ok(RecordAttachment {
        id: request.id.clone(),
        file_name,
        relative_path,
        mime_type: Some(format.1.into()),
        size: Some(metadata.len() as i64),
        content_sha256: Some(content_sha256),
        preview_relative_path: Some(preview_relative_path),
        width_px: Some(width as i64),
        height_px: Some(height as i64),
    })
}

pub fn insert_record_files(
    connection: &mut Connection,
    files_root: &Path,
    request: &InsertRecordFilesRequest,
) -> Result<Vec<RecordAttachment>, RecordServiceError> {
    if request.files.is_empty() || request.files.len() > 50 {
        return Err(RecordServiceError::Validation(
            "Choose between 1 and 50 files.".into(),
        ));
    }
    if !valid_id(&request.change_id) {
        return Err(RecordServiceError::Validation(
            "Change id contains unsupported characters.".into(),
        ));
    }
    if !request.archive_only && request.rendered_content.trim().is_empty() {
        return Err(RecordServiceError::Validation(
            "Record body cannot be empty.".into(),
        ));
    }
    for source in &request.files {
        if !valid_id(&source.id) {
            return Err(RecordServiceError::Validation(
                "Attachment id contains unsupported characters.".into(),
            ));
        }
        if !request.archive_only
            && !request
                .rendered_content
                .contains(&format!("labflow-file://{}", source.id))
        {
            return Err(RecordServiceError::Validation(
                "Record body must contain every inserted file reference.".into(),
            ));
        }
    }

    let current_json: String = connection
        .query_row(
            "SELECT current_data_json FROM records WHERE id=?1",
            [&request.record_id],
            |row| row.get(0),
        )
        .map_err(|_| RecordServiceError::NotFound("Record not found".into()))?;
    let mut current: Value = serde_json::from_str(&current_json)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    if !current.is_object() {
        return Err(RecordServiceError::Persistence(
            "Record data is invalid.".into(),
        ));
    }

    fs::create_dir_all(files_root)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    let mut attachments: Vec<RecordAttachment> = Vec::with_capacity(request.files.len());
    let mut created_directories: Vec<PathBuf> = Vec::with_capacity(request.files.len());
    for item in &request.files {
        let source = PathBuf::from(&item.source_path);
        let metadata = match fs::metadata(&source) {
            Ok(metadata) if metadata.is_file() && metadata.len() > 0 => metadata,
            Ok(_) => {
                for path in &created_directories {
                    remove_created_directory(path);
                }
                return Err(RecordServiceError::Validation(
                    "Selected attachment is empty or is not a file.".into(),
                ));
            }
            Err(error) => {
                for path in &created_directories {
                    remove_created_directory(path);
                }
                return Err(RecordServiceError::Validation(format!(
                    "Attachment cannot be read: {error}"
                )));
            }
        };
        let file_name = source
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                RecordServiceError::Validation("Attachment filename is invalid.".into())
            })?
            .to_owned();
        let directory = files_root.join(&item.id);
        if let Err(error) = fs::create_dir(&directory) {
            for path in &created_directories {
                remove_created_directory(path);
            }
            return Err(RecordServiceError::Conflict(format!(
                "Attachment already exists or cannot be created: {error}"
            )));
        }
        created_directories.push(directory.clone());
        let original_name = internal_original_name(&source);
        let original_path = directory.join(&original_name);
        if let Err(error) = fs::copy(&source, &original_path) {
            for path in &created_directories {
                remove_created_directory(path);
            }
            return Err(RecordServiceError::Persistence(error.to_string()));
        }
        let content_sha256 = match sha256_file(&original_path) {
            Ok(value) => value,
            Err(error) => {
                for path in &created_directories {
                    remove_created_directory(path);
                }
                return Err(error);
            }
        };
        if request.archive_only {
            let duplicate: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM attachments WHERE record_id=?1 AND content_sha256=?2)",
                params![request.record_id, content_sha256],
                |row| row.get(0),
            )?;
            if duplicate
                || attachments
                    .iter()
                    .any(|item| item.content_sha256.as_deref() == Some(content_sha256.as_str()))
            {
                for path in &created_directories {
                    remove_created_directory(path);
                }
                return Err(RecordServiceError::Conflict(
                    "本次记录中已存在内容相同的文件，请勿重复导入。".into(),
                ));
            }
        }
        let mut preview_relative_path = None;
        let mut width_px = None;
        let mut height_px = None;
        if request.archive_only {
            // Preview is optional: an unsupported or damaged image remains a usable original file.
            let preview = (|| {
                let reader = ImageReader::open(&original_path)
                    .ok()?
                    .with_guessed_format()
                    .ok()?;
                image_details(reader.format()?)?;
                let image = reader.decode().ok()?;
                let dimensions = (image.width(), image.height());
                image
                    .thumbnail(PREVIEW_MAX_EDGE, PREVIEW_MAX_EDGE)
                    .to_rgba8()
                    .save_with_format(directory.join("preview.png"), ImageFormat::Png)
                    .ok()?;
                Some(dimensions)
            })();
            if let Some((width, height)) = preview {
                preview_relative_path = Some(format!("files/{}/preview.png", item.id));
                width_px = Some(width as i64);
                height_px = Some(height as i64);
            }
        }
        attachments.push(RecordAttachment {
            id: item.id.clone(),
            file_name,
            relative_path: format!("files/{}/{}", item.id, original_name),
            mime_type: Some(mime_type_for_file(&source).into()),
            size: Some(metadata.len() as i64),
            content_sha256: Some(content_sha256),
            preview_relative_path,
            width_px,
            height_px,
        });
    }

    let old_content = current
        .get("renderedContent")
        .cloned()
        .unwrap_or(Value::Null);
    let new_content = if request.archive_only {
        old_content.clone()
    } else {
        json!(request.rendered_content)
    };
    if !request.archive_only {
        current["renderedContent"] = new_content.clone();
    }
    let transaction_result = (|| {
        let transaction = connection.transaction()?;
        for attachment in &attachments {
            transaction.execute(
                "INSERT INTO attachments (id,record_id,file_name,relative_path,mime_type,size,created_at,content_sha256,preview_relative_path,width_px,height_px) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![
                    attachment.id,
                    request.record_id,
                    attachment.file_name,
                    attachment.relative_path,
                    attachment.mime_type,
                    attachment.size,
                    request.created_at,
                    attachment.content_sha256,
                    attachment.preview_relative_path, attachment.width_px, attachment.height_px,
                ],
            )?;
        }
        transaction.execute(
            "UPDATE records SET current_data_json=?2,updated_at=?3 WHERE id=?1",
            params![request.record_id, current.to_string(), request.created_at],
        )?;
        if !request.archive_only {
            transaction.execute(
            "INSERT INTO record_changes (id,record_id,field_path,old_value_json,new_value_json,actor_id,changed_at) VALUES (?1,?2,'renderedContent',?3,?4,'local_user',?5)",
            params![request.change_id, request.record_id, old_content.to_string(), new_content.to_string(), request.created_at],
        )?;
        } else {
            transaction.execute(
                "INSERT INTO record_changes (id,record_id,field_path,old_value_json,new_value_json,actor_id,changed_at) VALUES (?1,?2,'attachments', 'null',?3,'local_user',?4)",
                params![request.change_id, request.record_id, serde_json::to_string(&attachments).map_err(|error| RecordServiceError::Persistence(error.to_string()))?, request.created_at],
            )?;
        }
        transaction.commit()?;
        Ok::<(), RecordServiceError>(())
    })();
    if let Err(error) = transaction_result {
        for path in &created_directories {
            remove_created_directory(path);
        }
        return Err(error);
    }
    Ok(attachments)
}

pub(crate) fn portable_file_path(app_data_root: &Path, relative_path: &str) -> Option<PathBuf> {
    let path = Path::new(relative_path);
    let mut components = path.components();
    if components.next() != Some(Component::Normal("files".as_ref())) {
        return None;
    }
    if components.any(|component| !matches!(component, Component::Normal(_))) {
        return None;
    }
    Some(app_data_root.join(path))
}

fn attachment_path(
    connection: &Connection,
    app_data_root: &Path,
    record_id: &str,
    attachment_id: &str,
) -> Result<(PathBuf, String), RecordServiceError> {
    if !valid_id(attachment_id) {
        return Err(RecordServiceError::Validation(
            "Attachment id is invalid.".into(),
        ));
    }
    let row: Option<(String, String)> = connection
        .query_row(
            "SELECT relative_path,file_name FROM attachments WHERE id=?1 AND record_id=?2",
            params![attachment_id, record_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (relative_path, file_name) =
        row.ok_or_else(|| RecordServiceError::NotFound("Attachment not found.".into()))?;
    let path = portable_file_path(app_data_root, &relative_path)
        .ok_or_else(|| RecordServiceError::Persistence("Attachment locator is invalid.".into()))?;
    if !path.is_file() {
        return Err(RecordServiceError::NotFound(
            "Attachment file is missing.".into(),
        ));
    }
    Ok((path, file_name))
}

fn unsafe_to_open(file_name: &str) -> bool {
    matches!(
        Path::new(file_name)
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "app"
                | "exe"
                | "msi"
                | "bat"
                | "cmd"
                | "com"
                | "scr"
                | "ps1"
                | "sh"
                | "command"
                | "jar"
                | "js"
                | "vbs"
                | "pkg"
                | "dmg"
        )
    )
}

pub fn save_record_attachment_as(
    connection: &Connection,
    app_data_root: &Path,
    record_id: &str,
    attachment_id: &str,
    destination: &Path,
) -> Result<(), RecordServiceError> {
    let (source, _) = attachment_path(connection, app_data_root, record_id, attachment_id)?;
    if destination.is_dir() {
        return Err(RecordServiceError::Validation(
            "Attachment destination must be a file.".into(),
        ));
    }
    fs::copy(source, destination)
        .map(|_| ())
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))
}

pub fn delete_record_attachment(
    connection: &mut Connection,
    files_root: &Path,
    request: &DeleteRecordAttachmentRequest,
) -> Result<DeleteRecordAttachmentResult, RecordServiceError> {
    if !valid_id(&request.attachment_id) || !valid_id(&request.change_id) {
        return Err(RecordServiceError::Validation(
            "Attachment or change id contains unsupported characters.".into(),
        ));
    }
    let attachment = read_attachment(connection, &request.record_id, &request.attachment_id)?;
    let raw_import_id: Option<String> = connection
        .query_row(
            "SELECT id FROM assay_raw_imports WHERE record_id=?1 AND attachment_id=?2",
            params![request.record_id, request.attachment_id],
            |row| row.get(0),
        )
        .optional()?;
    let measurement_ids = if let Some(import_id) = &raw_import_id {
        let mut statement =
            connection.prepare("SELECT id FROM assay_raw_measurements WHERE import_id=?1")?;
        let rows = statement.query_map([import_id], |row| row.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?);
        }
        ids
    } else {
        Vec::new()
    };

    let mut delta_ct_ids = Vec::new();
    if !measurement_ids.is_empty() {
        let mut statement = connection
            .prepare("SELECT id,config_json FROM qpcr_delta_ct_analyses WHERE record_id=?1")?;
        let rows = statement.query_map([&request.record_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, config_raw) = row?;
            let config: Value = serde_json::from_str(&config_raw)
                .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
            let uses_deleted_measurement =
                config["includedMeasurementIds"]
                    .as_array()
                    .is_some_and(|ids| {
                        ids.iter().filter_map(Value::as_str).any(|id| {
                            measurement_ids
                                .iter()
                                .any(|measurement_id| measurement_id == id)
                        })
                    });
            if uses_deleted_measurement {
                delta_ct_ids.push(id);
            }
        }
    }
    let delta_ct_ids_json = serde_json::to_string(&delta_ct_ids)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    let mut delta_delta_ct_ids = Vec::new();
    if !delta_ct_ids.is_empty() {
        let mut statement = connection.prepare(
            "SELECT id FROM qpcr_delta_delta_ct_analyses WHERE record_id=?1 AND delta_ct_analysis_id IN (SELECT value FROM json_each(?2))",
        )?;
        let rows = statement.query_map(params![request.record_id, delta_ct_ids_json], |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            delta_delta_ct_ids.push(row?);
        }
    }
    let delta_delta_ct_ids_json = serde_json::to_string(&delta_delta_ct_ids)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;

    let current_raw: String = connection
        .query_row(
            "SELECT current_data_json FROM records WHERE id=?1",
            [&request.record_id],
            |row| row.get(0),
        )
        .map_err(|_| RecordServiceError::NotFound("Record not found".into()))?;
    let mut current: Value = serde_json::from_str(&current_raw)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    let old_body = current
        .get("renderedContent")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let (new_body, removed_body_reference) =
        remove_attachment_references(&old_body, &request.attachment_id);
    if removed_body_reference {
        current["renderedContent"] = Value::String(new_body.clone());
    }
    let old_sections = current
        .get("analysisSections")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let mut removed_analysis_sections = false;
    if let Some(sections) = current
        .get_mut("analysisSections")
        .and_then(Value::as_array_mut)
    {
        let original_len = sections.len();
        sections.retain(|section| {
            let id = section.get("id").and_then(Value::as_str).unwrap_or("");
            !delta_ct_ids.iter().any(|candidate| candidate == id)
                && !delta_delta_ct_ids.iter().any(|candidate| candidate == id)
        });
        removed_analysis_sections = sections.len() != original_len;
    }
    let new_sections = current
        .get("analysisSections")
        .cloned()
        .unwrap_or_else(|| json!([]));

    let directory = files_root.join(&request.attachment_id);
    let staged_directory = files_root.join(format!(
        ".delete-{}-{}",
        request.attachment_id, request.change_id
    ));
    let staged = directory.exists();
    if staged {
        fs::rename(&directory, &staged_directory)
            .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    }

    let transaction_result = (|| {
        let transaction = connection.transaction()?;
        if !delta_delta_ct_ids.is_empty() {
            transaction.execute(
                "DELETE FROM qpcr_delta_delta_ct_analyses WHERE record_id=?1 AND id IN (SELECT value FROM json_each(?2))",
                params![request.record_id, delta_delta_ct_ids_json],
            )?;
        }
        if !delta_ct_ids.is_empty() {
            transaction.execute(
                "DELETE FROM qpcr_delta_ct_analyses WHERE record_id=?1 AND id IN (SELECT value FROM json_each(?2))",
                params![request.record_id, delta_ct_ids_json],
            )?;
        }
        let deleted_raw_measurements = if let Some(import_id) = &raw_import_id {
            let count = transaction.execute(
                "DELETE FROM assay_raw_measurements WHERE import_id=?1",
                [import_id],
            )?;
            transaction.execute("DELETE FROM assay_raw_imports WHERE id=?1", [import_id])?;
            count
        } else {
            0
        };
        transaction.execute(
            "DELETE FROM attachments WHERE id=?1 AND record_id=?2",
            params![request.attachment_id, request.record_id],
        )?;
        transaction.execute(
            "UPDATE records SET current_data_json=?2,updated_at=?3 WHERE id=?1",
            params![request.record_id, current.to_string(), request.changed_at],
        )?;
        transaction.execute(
            "INSERT INTO record_changes (id,record_id,field_path,old_value_json,new_value_json,actor_id,changed_at) VALUES (?1,?2,?3,?4,'null','local_user',?5)",
            params![
                format!("{}-attachment", request.change_id),
                request.record_id,
                format!("attachments.{}", request.attachment_id),
                attachment_json(&attachment)?,
                request.changed_at
            ],
        )?;
        if removed_body_reference {
            transaction.execute(
                "INSERT INTO record_changes (id,record_id,field_path,old_value_json,new_value_json,actor_id,changed_at) VALUES (?1,?2,'renderedContent',?3,?4,'local_user',?5)",
                params![
                    format!("{}-body", request.change_id),
                    request.record_id,
                    json!(old_body).to_string(),
                    json!(new_body).to_string(),
                    request.changed_at
                ],
            )?;
        }
        if removed_analysis_sections {
            transaction.execute(
                "INSERT INTO record_changes (id,record_id,field_path,old_value_json,new_value_json,actor_id,changed_at) VALUES (?1,?2,'analysisSections',?3,?4,'local_user',?5)",
                params![
                    format!("{}-analysis", request.change_id),
                    request.record_id,
                    old_sections.to_string(),
                    new_sections.to_string(),
                    request.changed_at
                ],
            )?;
        }
        transaction.commit()?;
        Ok::<usize, RecordServiceError>(deleted_raw_measurements)
    })();
    let deleted_raw_measurements = match transaction_result {
        Ok(count) => count,
        Err(error) => {
            if staged {
                let _ = fs::rename(&staged_directory, &directory);
            }
            return Err(error);
        }
    };
    let cleanup_warning = if staged {
        fs::remove_dir_all(&staged_directory)
            .err()
            .map(|error| format!("附件已从 Record 删除，但文件清理失败：{error}"))
    } else {
        None
    };
    Ok(DeleteRecordAttachmentResult {
        removed_body_reference,
        deleted_raw_measurements,
        deleted_analyses: delta_ct_ids.len() + delta_delta_ct_ids.len(),
        cleanup_warning,
    })
}

pub fn refresh_record_attachment(
    connection: &mut Connection,
    app_data_root: &Path,
    request: &RefreshRecordAttachmentRequest,
) -> Result<RefreshRecordAttachmentResult, RecordServiceError> {
    if !valid_id(&request.attachment_id) || !valid_id(&request.change_id) {
        return Err(RecordServiceError::Validation(
            "Attachment or change id contains unsupported characters.".into(),
        ));
    }
    let old = read_attachment(connection, &request.record_id, &request.attachment_id)?;
    let source = portable_file_path(app_data_root, &old.relative_path)
        .ok_or_else(|| RecordServiceError::Persistence("Attachment locator is invalid.".into()))?;
    let metadata = fs::metadata(&source).map_err(|error| {
        RecordServiceError::NotFound(format!("Attachment file is missing: {error}"))
    })?;
    if !metadata.is_file() {
        return Err(RecordServiceError::Validation(
            "Attachment path is not a file.".into(),
        ));
    }
    let content_sha256 = sha256_file(&source)?;
    let mime_type = mime_type_for_file(Path::new(&old.file_name)).to_owned();
    let directory = source.parent().ok_or_else(|| {
        RecordServiceError::Persistence("Attachment directory is invalid.".into())
    })?;
    let decoded_image = ImageReader::open(&source)
        .ok()
        .and_then(|reader| reader.with_guessed_format().ok())
        .and_then(|reader| image_details(reader.format()?).map(|details| (reader, details)))
        .and_then(|(reader, details)| reader.decode().ok().map(|image| (image, details)));
    let (preview_relative_path, width_px, height_px) =
        if let Some((image, _details)) = decoded_image {
            let preview_name = format!("preview-{}.png", &content_sha256[..16]);
            let preview_path = directory.join(&preview_name);
            let temporary_preview = directory.join(format!(".{preview_name}.tmp"));
            image
                .thumbnail(PREVIEW_MAX_EDGE, PREVIEW_MAX_EDGE)
                .to_rgba8()
                .save_with_format(&temporary_preview, ImageFormat::Png)
                .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
            if preview_path.exists() {
                fs::remove_file(&preview_path)
                    .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
            }
            fs::rename(&temporary_preview, &preview_path)
                .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
            (
                Some(format!("files/{}/{}", request.attachment_id, preview_name)),
                Some(image.width() as i64),
                Some(image.height() as i64),
            )
        } else {
            (None, None, None)
        };
    let refreshed = RecordAttachment {
        id: old.id.clone(),
        file_name: old.file_name.clone(),
        relative_path: old.relative_path.clone(),
        mime_type: Some(mime_type),
        size: Some(metadata.len() as i64),
        content_sha256: Some(content_sha256.clone()),
        preview_relative_path,
        width_px,
        height_px,
    };
    let changed = old.content_sha256 != refreshed.content_sha256
        || old.size != refreshed.size
        || old.mime_type != refreshed.mime_type
        || old.preview_relative_path != refreshed.preview_relative_path
        || old.width_px != refreshed.width_px
        || old.height_px != refreshed.height_px;
    if changed {
        let transaction = connection.transaction()?;
        transaction.execute(
            "UPDATE attachments SET mime_type=?3,size=?4,content_sha256=?5,preview_relative_path=?6,width_px=?7,height_px=?8 WHERE id=?1 AND record_id=?2",
            params![
                request.attachment_id,
                request.record_id,
                refreshed.mime_type,
                refreshed.size,
                refreshed.content_sha256,
                refreshed.preview_relative_path,
                refreshed.width_px,
                refreshed.height_px
            ],
        )?;
        transaction.execute(
            "UPDATE assay_raw_imports SET content_sha256=?3 WHERE attachment_id=?1 AND record_id=?2",
            params![request.attachment_id, request.record_id, content_sha256],
        )?;
        transaction.execute(
            "UPDATE records SET updated_at=?2 WHERE id=?1",
            params![request.record_id, request.changed_at],
        )?;
        transaction.execute(
            "INSERT INTO record_changes (id,record_id,field_path,old_value_json,new_value_json,actor_id,changed_at) VALUES (?1,?2,?3,?4,?5,'local_user',?6)",
            params![
                request.change_id,
                request.record_id,
                format!("attachments.{}", request.attachment_id),
                attachment_json(&old)?,
                attachment_json(&refreshed)?,
                request.changed_at
            ],
        )?;
        transaction.commit()?;
    }
    if let Some(old_preview) = &old.preview_relative_path {
        if Some(old_preview) != refreshed.preview_relative_path.as_ref()
            && old_preview != &old.relative_path
        {
            if let Some(path) = portable_file_path(app_data_root, old_preview) {
                let _ = fs::remove_file(path);
            }
        }
    }
    Ok(RefreshRecordAttachmentResult {
        changed,
        attachment: refreshed,
    })
}

pub fn open_record_attachment(
    connection: &Connection,
    app_data_root: &Path,
    record_id: &str,
    attachment_id: &str,
) -> Result<(), RecordServiceError> {
    let (path, file_name) = attachment_path(connection, app_data_root, record_id, attachment_id)?;
    if unsafe_to_open(&file_name) {
        return Err(RecordServiceError::Validation(
            "For safety, executable or installer attachments cannot be opened directly. Save the file first if you need it.".into(),
        ));
    }
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("/usr/bin/open");
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new("explorer.exe");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    command.arg(path).spawn().map(|_| ()).map_err(|error| {
        RecordServiceError::Persistence(format!("Cannot open attachment: {error}"))
    })
}

pub fn load_image_preview(
    connection: &Connection,
    app_data_root: &Path,
    attachment_id: &str,
) -> Result<AttachmentBytes, RecordServiceError> {
    if !valid_id(attachment_id) {
        return Err(RecordServiceError::Validation(
            "Attachment id is invalid.".into(),
        ));
    }
    let row: Option<(String, String)> = connection
        .query_row(
            "SELECT coalesce(preview_relative_path,relative_path), CASE WHEN preview_relative_path LIKE '%.png' THEN 'image/png' ELSE coalesce(mime_type,'application/octet-stream') END FROM attachments WHERE id=?1 AND mime_type LIKE 'image/%'",
            [attachment_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (relative_path, mime_type) =
        row.ok_or_else(|| RecordServiceError::NotFound("Image attachment not found.".into()))?;
    let path = portable_file_path(app_data_root, &relative_path).ok_or_else(|| {
        RecordServiceError::Persistence("Image attachment locator is invalid.".into())
    })?;
    // Bound encoded input before IPC/browser decode, including legacy locators.
    const MAX_PREVIEW_BYTES: u64 = 16 * 1024 * 1024;
    let file =
        File::open(path).map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_PREVIEW_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| RecordServiceError::Persistence(error.to_string()))?;
    if bytes.len() as u64 > MAX_PREVIEW_BYTES {
        return Err(RecordServiceError::Validation(
            "Preview exceeds 16 MiB; reinsert the image to regenerate it.".into(),
        ));
    }
    let (width, height) = ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|error| RecordServiceError::Validation(error.to_string()))?
        .into_dimensions()
        .map_err(|error| RecordServiceError::Validation(error.to_string()))?;
    if width > 2048 || height > 2048 {
        return Err(RecordServiceError::Validation(
            "Legacy image has no bounded preview; reinsert it to regenerate the preview.".into(),
        ));
    }
    Ok(AttachmentBytes { bytes, mime_type })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply_schema;

    fn workspace(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("labflow-image-{label}-{}", uuid::Uuid::new_v4()))
    }

    fn seeded_connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        apply_schema(&connection).unwrap();
        connection.execute_batch(
            "INSERT INTO experiments (id,experiment_code,title,description,color) VALUES ('e','EXP','Main','','#000');
             INSERT INTO tasks (id,experiment_id,title,start_time,end_time,status,updated_at) VALUES ('t','e','Task','2026-08-31T09:00','2026-08-31T10:00','completed','now');
             INSERT INTO records (id,task_id,experiment_id,protocol_id,protocol_snapshot_json,current_data_json,updated_at) VALUES ('r','t','e','p','{}','{\"renderedContent\":\"before\"}','now');",
        ).unwrap();
        connection
    }

    #[test]
    fn image_insert_copies_original_and_updates_record_atomically() {
        let root = workspace("insert");
        let files = root.join("files");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.png");
        image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]))
            .save(&source)
            .unwrap();
        let mut connection = seeded_connection();
        let request = InsertRecordImageRequest {
            id: "attachment-1".into(),
            record_id: "r".into(),
            source_path: source.to_string_lossy().into_owned(),
            rendered_content: "before\n\n![Image](labflow-attachment://attachment-1)".into(),
            change_id: "change-1".into(),
            created_at: "2026-08-31T09:30:00".into(),
        };
        let attachment = insert_record_image(&mut connection, &files, &request).unwrap();
        assert_eq!(attachment.width_px, Some(4));
        assert_eq!(attachment.height_px, Some(3));
        assert!(root.join(&attachment.relative_path).is_file());
        let current: String = connection
            .query_row(
                "SELECT current_data_json FROM records WHERE id='r'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(current.contains("labflow-attachment://attachment-1"));
        let loaded = load_image_preview(&connection, &root, "attachment-1").unwrap();
        assert_eq!(loaded.mime_type, "image/png");
        assert!(!loaded.bytes.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn image_insert_rejects_body_without_new_reference() {
        let root = workspace("missing-reference");
        fs::create_dir_all(&root).unwrap();
        let mut connection = seeded_connection();
        let request = InsertRecordImageRequest {
            id: "attachment-1".into(),
            record_id: "r".into(),
            source_path: root.join("missing.png").to_string_lossy().into_owned(),
            rendered_content: "unchanged".into(),
            change_id: "change-1".into(),
            created_at: "2026-08-31T09:30:00".into(),
        };
        let error =
            insert_record_image(&mut connection, &root.join("files"), &request).unwrap_err();
        assert_eq!(error.code(), "validation_error");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_insert_keeps_exact_bytes_and_can_be_saved_again() {
        let root = workspace("file-insert");
        let files = root.join("files");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("instrument.csv");
        fs::write(&source, b"well,value\nA1,0.42\n").unwrap();
        let mut connection = seeded_connection();
        let request = InsertRecordFilesRequest {
            archive_only: false,
            record_id: "r".into(),
            files: vec![RecordFileSource {
                id: "attachment-csv".into(),
                source_path: source.to_string_lossy().into_owned(),
            }],
            rendered_content: "before\n[附件：instrument.csv](labflow-file://attachment-csv)"
                .into(),
            change_id: "change-file".into(),
            created_at: "2026-08-31T09:31:00".into(),
        };
        let attachments = insert_record_files(&mut connection, &files, &request).unwrap();
        assert_eq!(attachments[0].mime_type.as_deref(), Some("text/csv"));
        assert_eq!(attachments[0].preview_relative_path, None);
        assert_eq!(
            fs::read(root.join(&attachments[0].relative_path)).unwrap(),
            fs::read(&source).unwrap()
        );
        let destination = root.join("saved.csv");
        save_record_attachment_as(&connection, &root, "r", "attachment-csv", &destination).unwrap();
        assert_eq!(fs::read(destination).unwrap(), fs::read(source).unwrap());
        assert!(save_record_attachment_as(
            &connection,
            &root,
            "wrong-record",
            "attachment-csv",
            &root.join("leak.csv")
        )
        .is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_preserves_body_rejects_duplicates_and_keeps_same_names() {
        let root = workspace("archive-files");
        fs::create_dir_all(root.join("other")).unwrap();
        let source = root.join("data.csv");
        fs::write(&source, b"original data").unwrap();
        let mut connection = seeded_connection();
        let mut request = InsertRecordFilesRequest {
            archive_only: true,
            record_id: "r".into(),
            files: vec![RecordFileSource {
                id: "file-one".into(),
                source_path: source.to_string_lossy().into_owned(),
            }],
            rendered_content: "must never replace body".into(),
            change_id: "archive-one".into(),
            created_at: "now".into(),
        };
        let files = root.join("files");
        let first = insert_record_files(&mut connection, &files, &request).unwrap();
        let body: String = connection
            .query_row(
                "SELECT current_data_json FROM records WHERE id='r'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["renderedContent"],
            "before"
        );
        request.files[0].id = "duplicate".into();
        request.change_id = "archive-two".into();
        assert!(insert_record_files(&mut connection, &files, &request).is_err());
        assert!(!files.join("duplicate").exists());
        let other = root.join("other/data.csv");
        fs::write(&other, b"different data").unwrap();
        request.files[0].source_path = other.to_string_lossy().into_owned();
        let second = insert_record_files(&mut connection, &files, &request).unwrap();
        assert_eq!(first[0].file_name, second[0].file_name);
        assert_ne!(first[0].relative_path, second[0].relative_path);
        assert_eq!(
            fs::read(root.join(&first[0].relative_path)).unwrap(),
            b"original data"
        );
        let history: i64 = connection
            .query_row(
                "SELECT count(*) FROM record_changes WHERE field_path='attachments'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(history, 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_image_has_bounded_preview_without_body_reference() {
        let root = workspace("archive-image");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("image.png");
        image::ImageBuffer::<image::Rgb<u8>, Vec<u8>>::new(1600, 10)
            .save(&source)
            .unwrap();
        let mut connection = seeded_connection();
        let request = InsertRecordFilesRequest {
            archive_only: true,
            record_id: "r".into(),
            files: vec![RecordFileSource {
                id: "image-one".into(),
                source_path: source.to_string_lossy().into_owned(),
            }],
            rendered_content: "".into(),
            change_id: "image-archive".into(),
            created_at: "now".into(),
        };
        let attachments =
            insert_record_files(&mut connection, &root.join("files"), &request).unwrap();
        assert_eq!(attachments[0].width_px, Some(1600));
        assert!(attachments[0].preview_relative_path.is_some());
        assert_eq!(
            fs::read(source).unwrap(),
            fs::read(root.join(&attachments[0].relative_path)).unwrap()
        );
        let preview = load_image_preview(&connection, &root, "image-one").unwrap();
        assert!(image::load_from_memory(&preview.bytes).unwrap().width() <= PREVIEW_MAX_EDGE);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_batch_failure_rolls_back_files_and_metadata() {
        let root = workspace("archive-rollback");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("data.csv");
        fs::write(&source, b"data").unwrap();
        let mut connection = seeded_connection();
        let request = InsertRecordFilesRequest {
            archive_only: true,
            record_id: "r".into(),
            files: vec![
                RecordFileSource {
                    id: "first".into(),
                    source_path: source.to_string_lossy().into_owned(),
                },
                RecordFileSource {
                    id: "missing".into(),
                    source_path: root.join("missing.csv").to_string_lossy().into_owned(),
                },
            ],
            rendered_content: "".into(),
            change_id: "rollback".into(),
            created_at: "now".into(),
        };
        assert!(insert_record_files(&mut connection, &root.join("files"), &request).is_err());
        assert!(!root.join("files/first").exists());
        let count: i64 = connection
            .query_row("SELECT count(*) FROM attachments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn attachment_delete_removes_body_reference_and_file_with_audit() {
        let root = workspace("delete-reference");
        let directory = root.join("files/attachment-one");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("result.csv"), b"result").unwrap();
        let mut connection = seeded_connection();
        connection.execute(
            "UPDATE records SET current_data_json=?1 WHERE id='r'",
            [json!({"renderedContent":"before\n[附件](labflow-file://attachment-one)\nafter"}).to_string()],
        ).unwrap();
        connection.execute(
            "INSERT INTO attachments (id,record_id,file_name,relative_path,mime_type,size,created_at,content_sha256) VALUES ('attachment-one','r','result.csv','files/attachment-one/result.csv','text/csv',6,'now','old')",
            [],
        ).unwrap();
        let result = delete_record_attachment(
            &mut connection,
            &root.join("files"),
            &DeleteRecordAttachmentRequest {
                record_id: "r".into(),
                attachment_id: "attachment-one".into(),
                change_id: "delete-one".into(),
                changed_at: "later".into(),
            },
        )
        .unwrap();
        assert!(result.removed_body_reference);
        assert!(!directory.exists());
        let body: String = connection
            .query_row(
                "SELECT json_extract(current_data_json,'$.renderedContent') FROM records WHERE id='r'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(body, "before\n\nafter");
        let attachment_count: i64 = connection
            .query_row("SELECT count(*) FROM attachments", [], |row| row.get(0))
            .unwrap();
        let audit_count: i64 = connection
            .query_row(
                "SELECT count(*) FROM record_changes WHERE id LIKE 'delete-one-%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attachment_count, 0);
        assert_eq!(audit_count, 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn raw_attachment_delete_removes_only_dependent_measurements_and_analyses() {
        let root = workspace("delete-raw");
        let directory = root.join("files/raw-one");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("raw.csv"), b"Well,Cq\nA1,20").unwrap();
        let mut connection = seeded_connection();
        connection
            .execute(
                "UPDATE records SET current_data_json=?1 WHERE id='r'",
                [json!({"renderedContent":"body","analysisSections":[
                    {"id":"delta-used","kind":"delta_ct"},
                    {"id":"delta-delta-used","kind":"delta_delta_ct"},
                    {"id":"delta-kept","kind":"delta_ct"},
                    {"id":"delta-delta-kept","kind":"delta_delta_ct"}
                ]})
                .to_string()],
            )
            .unwrap();
        connection.execute_batch(
            "INSERT INTO attachments (id,record_id,file_name,relative_path,created_at) VALUES ('raw-one','r','raw.csv','files/raw-one/raw.csv','now');
             INSERT INTO assay_plates (id,record_id,name,plate_model,created_at) VALUES ('plate','r','Plate','96','now');
             INSERT INTO assay_raw_imports (id,record_id,plate_id,attachment_id,metric_key,well_column,measurement_column,content_sha256,imported_at) VALUES ('import','r','plate','raw-one','cq','Well','Cq','old','now');
             INSERT INTO assay_raw_measurements (id,import_id,well_position,metric_key,numeric_value,text_value,raw_row_json) VALUES ('measurement-one','import','A1','cq',20,'20','{}');
             INSERT INTO assay_raw_measurements (id,import_id,well_position,metric_key,numeric_value,text_value,raw_row_json) VALUES ('measurement-two','import','A2','cq',21,'21','{}');
             INSERT INTO qpcr_delta_ct_analyses (id,record_id,name,config_json,result_json,created_at) VALUES ('delta-used','r','Used','{\"includedMeasurementIds\":[\"measurement-one\"]}','{}','now');
             INSERT INTO qpcr_delta_ct_analyses (id,record_id,name,config_json,result_json,created_at) VALUES ('delta-kept','r','Kept','{\"includedMeasurementIds\":[\"other-measurement\"]}','{}','now');
             INSERT INTO qpcr_delta_delta_ct_analyses (id,record_id,delta_ct_analysis_id,name,config_json,result_json,created_at) VALUES ('delta-delta-used','r','delta-used','Used 2','{}','{}','now');
             INSERT INTO qpcr_delta_delta_ct_analyses (id,record_id,delta_ct_analysis_id,name,config_json,result_json,created_at) VALUES ('delta-delta-kept','r','delta-kept','Kept 2','{}','{}','now');",
        ).unwrap();
        let result = delete_record_attachment(
            &mut connection,
            &root.join("files"),
            &DeleteRecordAttachmentRequest {
                record_id: "r".into(),
                attachment_id: "raw-one".into(),
                change_id: "delete-raw".into(),
                changed_at: "later".into(),
            },
        )
        .unwrap();
        assert_eq!(result.deleted_raw_measurements, 2);
        assert_eq!(result.deleted_analyses, 2);
        let kept_delta: i64 = connection
            .query_row(
                "SELECT count(*) FROM qpcr_delta_ct_analyses WHERE id='delta-kept'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let kept_delta_delta: i64 = connection
            .query_row(
                "SELECT count(*) FROM qpcr_delta_delta_ct_analyses WHERE id='delta-delta-kept'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let sections: String = connection
            .query_row(
                "SELECT json_extract(current_data_json,'$.analysisSections') FROM records WHERE id='r'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept_delta, 1);
        assert_eq!(kept_delta_delta, 1);
        assert!(!sections.contains("delta-used"));
        assert!(sections.contains("delta-kept"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refresh_updates_changed_file_metadata_and_audits_once() {
        let root = workspace("refresh");
        let directory = root.join("files/attachment-one");
        fs::create_dir_all(&directory).unwrap();
        let file = directory.join("result.csv");
        fs::write(&file, b"new result").unwrap();
        let mut connection = seeded_connection();
        connection.execute(
            "INSERT INTO attachments (id,record_id,file_name,relative_path,mime_type,size,created_at,content_sha256) VALUES ('attachment-one','r','result.csv','files/attachment-one/result.csv','text/csv',3,'now','old')",
            [],
        ).unwrap();
        let first = refresh_record_attachment(
            &mut connection,
            &root,
            &RefreshRecordAttachmentRequest {
                record_id: "r".into(),
                attachment_id: "attachment-one".into(),
                change_id: "refresh-one".into(),
                changed_at: "later".into(),
            },
        )
        .unwrap();
        assert!(first.changed);
        assert_eq!(first.attachment.size, Some(10));
        assert_ne!(first.attachment.content_sha256.as_deref(), Some("old"));
        let second = refresh_record_attachment(
            &mut connection,
            &root,
            &RefreshRecordAttachmentRequest {
                record_id: "r".into(),
                attachment_id: "attachment-one".into(),
                change_id: "refresh-two".into(),
                changed_at: "later-again".into(),
            },
        )
        .unwrap();
        assert!(!second.changed);
        let audit_count: i64 = connection
            .query_row(
                "SELECT count(*) FROM record_changes WHERE field_path='attachments.attachment-one'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(audit_count, 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn executable_attachments_are_not_opened_directly() {
        assert!(unsafe_to_open("installer.exe"));
        assert!(unsafe_to_open("analysis.command"));
        assert!(!unsafe_to_open("results.xlsx"));
        assert!(!unsafe_to_open("report.pdf"));
    }

    #[test]
    fn square_preview_fits_eight_mib_and_preserves_high_bit_depth_original() {
        let root = workspace("preview-budget");
        let files = root.join("files");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("square.png");
        // Previously this image reused the original: it is below the old 2048px cap.
        image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_pixel(
            1_600,
            1_600,
            image::Rgba([10_000, 20_000, 30_000, 65_535]),
        )
        .save(&source)
        .unwrap();
        let mut connection = seeded_connection();
        let request = InsertRecordImageRequest {
            id: "attachment-square".into(),
            record_id: "r".into(),
            source_path: source.to_string_lossy().into_owned(),
            rendered_content: "![Square](labflow-attachment://attachment-square)".into(),
            change_id: "change-square".into(),
            created_at: "2026-08-31T09:30:00".into(),
        };
        let attachment = insert_record_image(&mut connection, &files, &request).unwrap();
        assert_eq!(
            fs::read(root.join(&attachment.relative_path)).unwrap(),
            fs::read(&source).unwrap()
        );
        let loaded = load_image_preview(&connection, &root, "attachment-square").unwrap();
        let preview = image::load_from_memory(&loaded.bytes).unwrap();
        assert_eq!((preview.width(), preview.height()), (1_448, 1_448));
        assert_eq!(preview.color(), image::ColorType::Rgba8);
        assert!(preview.as_bytes().len() <= 8 * 1_024 * 1_024);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn oversized_image_keeps_original_and_serves_bounded_preview() {
        let root = workspace("preview");
        let files = root.join("files");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("wide.png");
        image::RgbaImage::from_pixel(3_000, 10, image::Rgba([40, 50, 60, 255]))
            .save(&source)
            .unwrap();
        let mut connection = seeded_connection();
        let request = InsertRecordImageRequest {
            id: "attachment-wide".into(),
            record_id: "r".into(),
            source_path: source.to_string_lossy().into_owned(),
            rendered_content: "![Wide](labflow-attachment://attachment-wide)".into(),
            change_id: "change-wide".into(),
            created_at: "2026-08-31T09:30:00".into(),
        };
        let attachment = insert_record_image(&mut connection, &files, &request).unwrap();
        assert_ne!(
            attachment.preview_relative_path,
            Some(attachment.relative_path.clone())
        );
        assert!(root.join(&attachment.relative_path).is_file());
        let loaded = load_image_preview(&connection, &root, "attachment-wide").unwrap();
        let preview = image::load_from_memory(&loaded.bytes).unwrap();
        assert_eq!(preview.width(), PREVIEW_MAX_EDGE);
        assert!(preview.height() <= PREVIEW_MAX_EDGE);
        fs::remove_dir_all(root).unwrap();
    }
}

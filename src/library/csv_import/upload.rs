use super::MAX_CSV_SIZE;
use actix_multipart::Multipart;
use futures_util::TryStreamExt;

pub(super) struct CsvUpload {
    pub(super) csv_bytes: Vec<u8>,
    pub(super) mapping_json: Option<String>,
}

pub(super) enum CsvUploadError {
    Multipart(actix_multipart::MultipartError),
    FileTooLarge,
    MappingTooLarge,
}

impl From<actix_multipart::MultipartError> for CsvUploadError {
    fn from(error: actix_multipart::MultipartError) -> Self {
        Self::Multipart(error)
    }
}

pub(super) async fn read_csv_upload(mut multipart: Multipart) -> Result<CsvUpload, CsvUploadError> {
    let mut upload = CsvUpload {
        csv_bytes: Vec::new(),
        mapping_json: None,
    };
    while let Some(mut field) = multipart.try_next().await? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "csv_file" {
            while let Some(chunk) = field.try_next().await? {
                if upload.csv_bytes.len() + chunk.len() > MAX_CSV_SIZE {
                    return Err(CsvUploadError::FileTooLarge);
                }
                upload.csv_bytes.extend_from_slice(&chunk);
            }
        } else if name == "column_mapping" {
            let mut value = Vec::new();
            while let Some(chunk) = field.try_next().await? {
                if value.len() + chunk.len() > 2_048 {
                    return Err(CsvUploadError::MappingTooLarge);
                }
                value.extend_from_slice(&chunk);
            }
            upload.mapping_json = Some(String::from_utf8_lossy(&value).into_owned());
        }
    }
    Ok(upload)
}

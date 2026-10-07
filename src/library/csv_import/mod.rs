use crate::{
    auth::{active_user, is_guest},
    db,
    state::{AppState, database},
};
use actix_identity::Identity;
use actix_multipart::Multipart;
use actix_web::{Error, HttpResponse, web::Data};
use duckdb::params;
use maud::html;
use uuid::Uuid;

const MAX_CSV_SIZE: usize = 5 * 1024 * 1024;

mod mapping;
mod markup;
#[cfg(test)]
mod tests;
mod upload;

use mapping::{
    ColumnMapping, ImportedSong, cell, optional_cell, parse_csv, request_column_mapping,
    valid_mapping,
};
use markup::{csv_message, csv_preview_markup};
use upload::{CsvUploadError, read_csv_upload};

pub async fn csv_import(
    multipart: Multipart,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = active_user(&state, identity.as_ref())? else {
        return Ok(csv_message("Please sign in before importing songs.", true));
    };
    if is_guest(&state, identity.as_ref())? {
        return Ok(HttpResponse::Forbidden().body("Guest accounts cannot add or edit songs."));
    }

    let upload = match read_csv_upload(multipart).await {
        Ok(upload) => upload,
        Err(CsvUploadError::Multipart(error)) => return Err(error.into()),
        Err(CsvUploadError::FileTooLarge) => {
            return Ok(csv_message("CSV files must be 5 MB or smaller.", true));
        }
        Err(CsvUploadError::MappingTooLarge) => {
            return Ok(csv_message(
                "The column mapping was invalid. Please preview the file again.",
                true,
            ));
        }
    };
    if upload.csv_bytes.is_empty() {
        return Ok(csv_message(
            "Choose a CSV file to preview its columns.",
            true,
        ));
    }
    let records = match parse_csv(&upload.csv_bytes) {
        Ok(records) => records,
        Err(error) => {
            log::info!("Could not parse CSV import: {error:#}");
            return Ok(csv_message(
                "This file could not be read as a CSV. Check its format and try again.",
                true,
            ));
        }
    };
    let width = records
        .iter()
        .map(csv::StringRecord::len)
        .max()
        .unwrap_or(0);

    if let Some(mapping_json) = upload.mapping_json {
        let mapping = match import_mapping(&mapping_json, width) {
            Ok(mapping) => mapping,
            Err(message) => return Ok(csv_message(message, true)),
        };
        import_csv_songs(&state, &user_id, &records, &mapping)
    } else {
        Ok(preview_csv_mapping(&state, &records, width).await)
    }
}

async fn preview_csv_mapping(
    state: &AppState,
    records: &[csv::StringRecord],
    width: usize,
) -> HttpResponse {
    if !state.inference.configured() {
        return csv_message("CSV column matching is not configured.", true);
    }
    let mapping = match request_column_mapping(state, records, width).await {
        Ok(mapping) => mapping,
        Err(error) => {
            log::warn!("Could not match CSV song columns: {error:#}");
            return csv_message(
                "Columns could not be matched. Check the CSV and inference service, then try again.",
                true,
            );
        }
    };
    if !valid_mapping(&mapping, width) {
        return csv_message(
            "The detected columns were not usable. Check that the file includes artist and title columns.",
            true,
        );
    }
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(csv_preview_markup(records, &mapping).into_string())
}

fn import_mapping(mapping_json: &str, width: usize) -> Result<ColumnMapping, &'static str> {
    let mapping: ColumnMapping = serde_json::from_str(mapping_json)
        .map_err(|_| "Preview the file columns before importing.")?;
    if !valid_mapping(&mapping, width) {
        return Err(
            "The column mapping no longer matches this file. Preview it again before importing.",
        );
    }
    if mapping.title.is_none() || mapping.artist.is_none() {
        return Err("Preview the file columns before importing.");
    }
    Ok(mapping)
}

fn import_csv_songs(
    state: &Data<AppState>,
    user_id: &str,
    records: &[csv::StringRecord],
    mapping: &ColumnMapping,
) -> Result<HttpResponse, Error> {
    let (Some(title_index), Some(artist_index)) = (mapping.title, mapping.artist) else {
        return Ok(csv_message(
            "Preview the file columns before importing.",
            true,
        ));
    };
    let mut songs = Vec::new();
    let mut skipped = 0;
    for (row_index, record) in records.iter().enumerate() {
        if mapping.header_row && row_index == 0 {
            continue;
        }
        let title = cell(record, title_index).trim().to_string();
        let artist = cell(record, artist_index).trim().to_string();
        if title.is_empty() || artist.is_empty() {
            skipped += 1;
            continue;
        }
        let year = mapping
            .year
            .and_then(|index| cell(record, index).trim().parse::<i16>().ok());
        songs.push(ImportedSong {
            title,
            artist,
            album: optional_cell(record, mapping.album),
            year,
            genre: optional_cell(record, mapping.genre),
        });
    }
    if songs.is_empty() {
        return Ok(csv_message(
            "No rows with both a title and artist were found to import.",
            true,
        ));
    }

    let mut db = database(state).map_err(actix_web::error::ErrorInternalServerError)?;
    let transaction = db
        .transaction()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let uploaded_at = chrono::Utc::now().to_rfc3339();
    for song in &songs {
        let song_id = Uuid::new_v4().to_string();
        transaction
            .execute(
                "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status) VALUES (?,?,?,?,?, ?,X'',?,?, 'ready')",
                params![
                    song_id,
                    song.title,
                    song.artist,
                    song.album,
                    song.year,
                    song.genre,
                    user_id,
                    uploaded_at,
                ],
            )
            .map_err(actix_web::error::ErrorInternalServerError)?;
        db::record_agent_song_change(&transaction, &song_id)
            .map_err(actix_web::error::ErrorInternalServerError)?;
    }
    transaction
        .commit()
        .map_err(actix_web::error::ErrorInternalServerError)?;

    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(
            html! {
                div class="alert alert-success" role="status" {
                    p { "Imported " (songs.len()) " song" @if songs.len() != 1 { "s" } ". "
                        @if skipped > 0 { "Skipped " (skipped) " row" @if skipped != 1 { "s" } " without a title or artist." }
                    }
                    a class="link" href="/library" { "Refresh library" }
                }
            }
            .into_string(),
        ))
}

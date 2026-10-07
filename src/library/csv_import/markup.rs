use super::mapping::{ColumnMapping, cell, optional_cell};
use actix_web::HttpResponse;
use maud::{Markup, html};

pub(super) fn csv_preview_markup(records: &[csv::StringRecord], mapping: &ColumnMapping) -> Markup {
    let mapping_json = serde_json::to_string(mapping).unwrap_or_default();
    let rows = records
        .iter()
        .enumerate()
        .filter(|(index, _)| !(mapping.header_row && *index == 0))
        .filter_map(|(_, record)| {
            let title = cell(record, mapping.title?).trim();
            let artist = cell(record, mapping.artist?).trim();
            (!title.is_empty() && !artist.is_empty()).then(|| {
                (
                    title.to_string(),
                    artist.to_string(),
                    optional_cell(record, mapping.album),
                    mapping
                        .year
                        .map(|index| cell(record, index).trim().to_string())
                        .unwrap_or_default(),
                    optional_cell(record, mapping.genre),
                )
            })
        })
        .take(5)
        .collect::<Vec<_>>();
    html! {
        div class="csv-import-preview" {
            div class="alert alert-info" role="status" {
                "Detected columns: title " (column_number(mapping.title))
                ", artist " (column_number(mapping.artist))
                @if mapping.album.is_some() { ", album " (column_number(mapping.album)) }
                @if mapping.year.is_some() { ", year " (column_number(mapping.year)) }
                @if mapping.genre.is_some() { ", genre " (column_number(mapping.genre)) }
                ". "
                @if mapping.header_row { "The first row will be skipped as a header." }
            }
            @if rows.is_empty() {
                p class="field-hint" { "No rows with both a title and artist were found in the sample." }
            } @else {
                div class="table-wrap" {
                    table class="table table-zebra" {
                        thead { tr { th { "Title" } th { "Artist" } th { "Album" } th { "Year" } th { "Genre" } } }
                        tbody {
                            @for (title, artist, album, year, genre) in &rows {
                                tr { td { (title) } td { (artist) } td { (album) } td { (year) } td { (genre) } }
                            }
                        }
                    }
                }
            }
            input type="hidden" name="column_mapping" value=(mapping_json);
            div class="form-actions" {
                button class="btn btn-primary btn-sm" type="submit" {
                    "Import songs"
                }
            }
        }
    }
}

fn column_number(index: Option<usize>) -> String {
    index.map_or_else(|| "not found".to_string(), |index| (index + 1).to_string())
}

pub(super) fn csv_message(message: &str, is_error: bool) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(
            html! {
                div class=(if is_error { "alert alert-error" } else { "alert alert-success" }) role="status" { (message) }
            }
            .into_string(),
        )
}

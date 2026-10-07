use super::*;

#[test]
fn parses_headerless_csv_and_maps_only_song_fields() {
    let records = parse_csv(b"1,Bing Crosby,White Christmas,1942,39.903,23.929,5.7,2.185,0.54\n")
        .expect("parse sample CSV");
    let mapping = ColumnMapping {
        title: Some(2),
        artist: Some(1),
        album: None,
        year: Some(3),
        genre: None,
        header_row: false,
    };

    assert!(valid_mapping(&mapping, 9));
    let preview = csv_preview_markup(&records, &mapping).into_string();
    assert!(preview.contains("White Christmas"));
    assert!(preview.contains("Bing Crosby"));
    assert!(preview.contains("1942"));
    assert!(!preview.contains("39.903"));
    assert!(preview.contains("&quot;title&quot;:2"));
}

#[test]
fn skips_detected_header_and_handles_csv_bom_and_quoted_commas() {
    let records = parse_csv(
        b"\xef\xbb\xbfArtist,Track,Year\n\"Bing Crosby, Jr.\",\"White Christmas, Live\",1942\n",
    )
    .expect("parse headered CSV");
    let mapping = ColumnMapping {
        title: Some(1),
        artist: Some(0),
        album: None,
        year: Some(2),
        genre: None,
        header_row: true,
    };

    let preview = csv_preview_markup(&records, &mapping).into_string();
    assert!(preview.contains("White Christmas, Live"));
    assert!(preview.contains("Bing Crosby, Jr."));
    assert!(!preview.contains("Artist</td>"));
    assert!(valid_mapping(&mapping, 3));
}

#[test]
fn rejects_empty_csv_and_out_of_range_or_missing_required_columns() {
    assert!(parse_csv(b"\n").is_err());
    assert!(!valid_mapping(
        &ColumnMapping {
            title: Some(3),
            artist: Some(1),
            album: None,
            year: None,
            genre: None,
            header_row: false,
        },
        3,
    ));
    assert!(!valid_mapping(
        &ColumnMapping {
            title: Some(1),
            artist: None,
            album: None,
            year: None,
            genre: None,
            header_row: false,
        },
        3,
    ));
}

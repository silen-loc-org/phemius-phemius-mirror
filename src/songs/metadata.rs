use std::num::ParseIntError;

/// Parses an optional song year into the database's compact SMALLINT value.
pub(super) fn parse_year(year: &str) -> Result<Option<i16>, ParseIntError> {
    let year = year.trim();
    if year.is_empty() {
        Ok(None)
    } else {
        year.parse().map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_years_parse_as_optional_smallints() {
        assert_eq!(parse_year("1959"), Ok(Some(1959)));
        assert_eq!(parse_year("  "), Ok(None));
        assert!(parse_year("unknown").is_err());
        assert!(parse_year("32768").is_err());
    }
}

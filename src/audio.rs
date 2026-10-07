use anyhow::{Result, anyhow};
use flacenc::{bitsink::ByteSink, component::BitRepr, error::Verify, source::MemSource};
use metaflac::Tag as FlacTag;
use std::io::Cursor;
use symphonia::core::{
    audio::{AudioBuffer, Signal},
    codecs::DecoderOptions,
    errors::Error as SymphoniaError,
    formats::FormatOptions,
    io::{MediaSourceStream, MediaSourceStreamOptions},
    meta::{MetadataOptions, StandardTagKey, Value},
    probe::Hint,
    sample::i24,
};

/// Descriptive fields for a track, used both as fallback values and as the
/// authoritative tags written onto the encoded FLAC.
pub struct TrackMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    pub genre: String,
}

/// A decoded track: FLAC bytes plus the metadata that ended up in the tags.
pub struct ConvertedSong {
    pub flac: Vec<u8>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    pub genre: String,
}

/// Decodes an uploaded audio file and re-encodes it as tagged FLAC.
///
/// Fields already filled in on `form` win over the tags found in the source
/// file, so a user-supplied title is never overwritten by stale embedded
/// metadata. Source tags are preserved for keys Phemius does not map.
pub fn convert_to_flac(source: &[u8], form: TrackMetadata) -> Result<ConvertedSong> {
    let mut metadata = form;
    let decoded = decode_audio(source, &mut metadata)?;
    let flac = encode_flac(&decoded)?;
    let tagged_flac = write_metadata(&flac, decoded.source_tags, &metadata)?;

    Ok(ConvertedSong {
        flac: tagged_flac,
        title: metadata.title,
        artist: metadata.artist,
        album: metadata.album,
        year: metadata.year,
        genre: metadata.genre,
    })
}

struct DecodedAudio {
    samples: Vec<i32>,
    sample_rate: u32,
    channels: usize,
    source_tags: Vec<(String, String)>,
}

/// Decodes the source and fills blank metadata fields from its tags.
fn decode_audio(source: &[u8], metadata: &mut TrackMetadata) -> Result<DecodedAudio> {
    let media = MediaSourceStream::new(
        Box::new(Cursor::new(source.to_vec())),
        MediaSourceStreamOptions::default(),
    );
    let hint = Hint::new();
    let probe = symphonia::default::get_probe().format(
        &hint,
        media,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?;
    let mut format = probe.format;
    let track = format
        .default_track()
        .ok_or_else(|| anyhow!("audio file has no audio track"))?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let mut source_tags = Vec::new();
    if let Some(revision) = format.metadata().skip_to_latest() {
        for tag in revision.tags() {
            let value = match &tag.value {
                Value::String(value) => value.clone(),
                Value::UnsignedInt(value) => value.to_string(),
                Value::SignedInt(value) => value.to_string(),
                _ => continue,
            };
            source_tags.push((tag.key.clone(), value.clone()));
            let field = match tag.std_key {
                Some(StandardTagKey::TrackTitle) => Some(&mut metadata.title),
                Some(StandardTagKey::Artist) => Some(&mut metadata.artist),
                Some(StandardTagKey::Album) => Some(&mut metadata.album),
                Some(
                    StandardTagKey::Date
                    | StandardTagKey::ReleaseDate
                    | StandardTagKey::OriginalDate,
                ) => Some(&mut metadata.year),
                Some(StandardTagKey::Genre) => Some(&mut metadata.genre),
                _ => None,
            };
            if let Some(field) = field
                && field.is_empty()
            {
                *field = value;
            }
        }
    }
    let mut audio_decoder =
        symphonia::default::get_codecs().make(&params, &DecoderOptions::default())?;
    let mut samples = Vec::new();
    let mut sample_rate = None;
    let mut channels = None;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(error) => return Err(error.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let audio_buf = match audio_decoder.decode(&packet) {
            Ok(audio_buf) => audio_buf,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        let spec = *audio_buf.spec();
        let num_channels = spec.channels.count();
        if num_channels == 0 || num_channels > 8 {
            return Err(anyhow!("unsupported audio channel count: {num_channels}"));
        }
        if sample_rate.is_some_and(|rate| rate != spec.rate)
            || channels.is_some_and(|count| count != num_channels)
        {
            return Err(anyhow!("audio stream changes format during decoding"));
        }
        sample_rate = Some(spec.rate);
        channels = Some(num_channels);
        let mut integer_audio = AudioBuffer::<i24>::new(audio_buf.capacity() as u64, spec);
        audio_buf.convert(&mut integer_audio);
        for frame in 0..integer_audio.frames() {
            for channel in 0..num_channels {
                samples.push(integer_audio.chan(channel)[frame].inner());
            }
        }
    }
    let sample_rate =
        sample_rate.ok_or_else(|| anyhow!("audio file contains no decodable samples"))?;
    let channels = channels.ok_or_else(|| anyhow!("audio file contains no channels"))?;
    Ok(DecodedAudio {
        samples,
        sample_rate,
        channels,
        source_tags,
    })
}

/// Encodes decoded PCM as a valid FLAC stream.
fn encode_flac(decoded: &DecodedAudio) -> Result<Vec<u8>> {
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, error)| anyhow!("invalid FLAC encoder configuration: {error}"))?;
    let pcm = MemSource::from_samples(
        &decoded.samples,
        decoded.channels,
        24,
        decoded.sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, pcm, config.block_size)
        .map_err(|error| anyhow!("FLAC encoding failed: {error}"))?;
    let mut sink = ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|error| anyhow!("FLAC stream serialization failed: {error}"))?;
    let flac = sink.into_inner();
    if flac.is_empty() || !flac.starts_with(b"fLaC") {
        return Err(anyhow!("FLAC encoder returned an invalid stream"));
    }
    Ok(flac)
}

/// Preserves source tags while replacing mapped fields with the final metadata.
fn write_metadata(
    flac: &[u8],
    source_tags: Vec<(String, String)>,
    metadata: &TrackMetadata,
) -> Result<Vec<u8>> {
    let original_metadata_end = flac_metadata_end(flac)?;
    let mut tag = FlacTag::read_from(&mut Cursor::new(flac))?;
    for (key, value) in source_tags {
        tag.set_vorbis(key, vec![value]);
    }
    tag.set_vorbis("TITLE", vec![metadata.title.clone()]);
    tag.set_vorbis("ARTIST", vec![metadata.artist.clone()]);
    if !metadata.album.is_empty() {
        tag.set_vorbis("ALBUM", vec![metadata.album.clone()]);
    }
    if !metadata.year.is_empty() {
        tag.set_vorbis("DATE", vec![metadata.year.clone()]);
    }
    if !metadata.genre.is_empty() {
        tag.set_vorbis("GENRE", vec![metadata.genre.clone()]);
    }
    let mut tagged = Vec::new();
    tag.write_to(&mut tagged)?;
    if original_metadata_end > flac.len() {
        return Err(anyhow!("invalid FLAC metadata length"));
    }
    tagged.extend_from_slice(&flac[original_metadata_end..]);
    Ok(tagged)
}

/// Returns the offset of the audio frames, i.e. the end of the metadata blocks.
fn flac_metadata_end(flac: &[u8]) -> Result<usize> {
    if !flac.starts_with(b"fLaC") {
        return Err(anyhow!("invalid FLAC header"));
    }
    let mut offset = 4;
    loop {
        let header = flac
            .get(offset..offset + 4)
            .ok_or_else(|| anyhow!("truncated FLAC metadata"))?;
        let is_last = header[0] & 0x80 != 0;
        let block_length =
            (usize::from(header[1]) << 16) | (usize::from(header[2]) << 8) | usize::from(header[3]);
        offset = offset
            .checked_add(4 + block_length)
            .ok_or_else(|| anyhow!("FLAC metadata length overflow"))?;
        if offset > flac.len() {
            return Err(anyhow!("truncated FLAC metadata block"));
        }
        if is_last {
            return Ok(offset);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcodes_wav_to_tagged_flac_in_memory() {
        let samples: Vec<i16> = (0..800).map(|sample| sample * 20 - 8_000).collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let data_length = u32::try_from(samples.len() * 2).expect("small WAV test data");
        wav.extend_from_slice(&(36_u32 + data_length).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&8_000_u32.to_le_bytes());
        wav.extend_from_slice(&16_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_length.to_le_bytes());
        for sample in samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }

        let converted = convert_to_flac(
            &wav,
            TrackMetadata {
                title: "Form title".to_string(),
                artist: "Form artist".to_string(),
                album: String::new(),
                year: String::new(),
                genre: String::new(),
            },
        )
        .expect("convert WAV");
        assert!(converted.flac.starts_with(b"fLaC"));
        assert_eq!(converted.title, "Form title");
        assert_eq!(converted.artist, "Form artist");
        let tags = FlacTag::read_from(&mut Cursor::new(converted.flac.as_slice()))
            .expect("read FLAC tags");
        assert_eq!(
            tags.get_vorbis("TITLE")
                .and_then(|mut values| values.next()),
            Some("Form title")
        );
    }
}

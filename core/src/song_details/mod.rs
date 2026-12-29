//! What a song's file says besides its title, artist and album: genres, composers and the year. Phones sort and filter by it.

mod genre_codes;
mod tag_words;

use lofty::aac::AacFile;
use lofty::config::ParseOptions;
use lofty::error::Result;
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::id3::v2::{FrameId, Id3v2Tag};
use lofty::iff::aiff::AiffFile;
use lofty::iff::wav::WavFile;
use lofty::mp4::{AtomData, AtomIdent, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag, TagExt};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::path::Path;

const GENRE_FRAME: FrameId<'static> = FrameId::Valid(Cow::Borrowed("TCON"));
const GENRE_CODE_ATOM: AtomIdent<'static> = AtomIdent::Fourcc(*b"gnre");

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
/// What is known of a song besides its title, artist and album. What the file does not say is left out when it is written.
pub struct SongDetails {
    /// Its genres, each once, in the order of the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    /// Its composers, each once, in the order of the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composers: Vec<String>,
    /// The year the file gives; 0 when it gives none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub year: u32,
}

fn is_zero(year: &u32) -> bool {
    *year == 0
}

impl SongDetails {
    /// True when the file says none of it.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn of(file: &FileTags) -> Self {
        let genres = if file.genres.is_empty() {
            file.said(&ItemKey::Genre)
        } else {
            file.genres.clone()
        };
        let dates = [
            file.said(&ItemKey::RecordingDate),
            file.said(&ItemKey::Year),
        ]
        .concat();
        Self {
            genres: tag_words::genres(&genres),
            composers: tag_words::composers(&file.said(&ItemKey::Composer)),
            year: dates
                .iter()
                .map(|date| tag_words::year(date))
                .find(|&year| year > 0)
                .unwrap_or(0),
        }
    }
}

/// A file's tags, and its genres in the file's own words where lofty would change them: it makes "(4)Eurodisco" two genres, takes the
/// brackets off "(Live)" and has other names for some codes than the phones.
pub(crate) struct FileTags {
    pub(crate) tagged: TaggedFile,
    genres: Vec<String>,
}

impl FileTags {
    /// Reads a file once. What kind it is follows from its ending.
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let probe = Probe::open(path)?;
        let options = ParseOptions::default();
        let (tagged, genres) = match probe.file_type() {
            Some(FileType::Mpeg) => {
                let file = MpegFile::read_from(&mut probe.into_inner(), options)?;
                let genres = mpeg_genres(&file);
                (file.into(), genres)
            }
            Some(FileType::Aac) => {
                let file = AacFile::read_from(&mut probe.into_inner(), options)?;
                let genres = id3_genres(file.id3v2());
                (file.into(), genres)
            }
            Some(FileType::Wav) => {
                let file = WavFile::read_from(&mut probe.into_inner(), options)?;
                let genres = id3_genres(file.id3v2());
                (file.into(), genres)
            }
            Some(FileType::Aiff) => {
                let file = AiffFile::read_from(&mut probe.into_inner(), options)?;
                let genres = id3_genres(file.id3v2());
                (file.into(), genres)
            }
            Some(FileType::Mp4) => {
                // Without this the number of a genre is gone, and lofty's name for it is there instead.
                let mut options = options;
                options.implicit_conversions(false);
                let file = Mp4File::read_from(&mut probe.into_inner(), options)?;
                let genres = mp4_code_genres(&file);
                (file.into(), genres)
            }
            _ => (probe.read()?, Vec::new()),
        };
        Ok(Self { tagged, genres })
    }

    /// The tag that names the song.
    pub(crate) fn tag(&self) -> Option<&Tag> {
        self.tagged
            .primary_tag()
            .or_else(|| self.tagged.first_tag())
    }

    /// What the song's own tag says, or else the first other tag that says it.
    fn said(&self, key: &ItemKey) -> Vec<String> {
        self.tag()
            .into_iter()
            .chain(self.tagged.tags())
            .map(|tag| tag.get_strings(key).map(str::to_string).collect::<Vec<_>>())
            .find(|said| !said.is_empty())
            .unwrap_or_default()
    }
}

fn id3_genres(tag: Option<&Id3v2Tag>) -> Vec<String> {
    tag.and_then(|tag| tag.get_text(&GENRE_FRAME))
        .map(|text| vec![text.to_string()])
        .unwrap_or_default()
}

/// From the newer tag, or else the number in the oldest one.
fn mpeg_genres(file: &MpegFile) -> Vec<String> {
    let genres = id3_genres(file.id3v2());
    if !genres.is_empty() || file.ape().is_some() {
        return genres;
    }
    file.id3v1()
        .and_then(|tag| tag.genre)
        .and_then(|code| genre_codes::name(code.into()))
        .map(|name| vec![name.to_string()])
        .unwrap_or_default()
}

/// The genres an MP4 gives as numbers, which count from 1. Empty when it has them in words.
fn mp4_code_genres(file: &Mp4File) -> Vec<String> {
    let Some(tag) = file.ilst() else {
        return Vec::new();
    };
    if tag.contains(&AtomIdent::Fourcc(*b"\xa9gen")) {
        return Vec::new();
    }
    tag.get(&GENRE_CODE_ATOM)
        .into_iter()
        .flat_map(|atom| atom.data())
        .filter_map(|data| match data {
            AtomData::Unknown { data, .. } => {
                let code = u16::from_be_bytes(data.get(..2)?.try_into().ok()?);
                genre_codes::name(usize::from(code).checked_sub(1)?)
            }
            _ => None,
        })
        .map(str::to_string)
        .collect()
}

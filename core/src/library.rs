//! The music folders you add, read in place: nothing is copied or moved.
use crate::song_details::{FileTags, SongDetails};
use base64::Engine as _;
use lofty::prelude::*;
use lofty::tag::ItemKey;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const AUDIO: [&str; 11] = [
    "mp3", "flac", "m4a", "aac", "wav", "aif", "aiff", "ogg", "oga", "opus", "alac",
];

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
/// A song's ReplayGain tags, in dB (gain) and linear (peak).
pub struct ReplayGain {
    /// Gain to bring the song to the reference level.
    pub track_gain: Option<f32>,
    /// Gain to bring the album to the reference level.
    pub album_gain: Option<f32>,
    /// The song's highest sample.
    pub track_peak: Option<f32>,
    /// The album's highest sample.
    pub album_peak: Option<f32>,
}

impl ReplayGain {
    /// "-6.50 dB" and "0.98765" are both understood.
    fn number(value: &str) -> Option<f32> {
        let clean = value.trim();
        let clean = if clean.to_lowercase().ends_with("db") {
            clean[..clean.len() - 2].trim()
        } else {
            clean
        };
        clean.parse().ok()
    }
    /// The linear gain under a levelling mode: 1 for untagged songs, and a boost never clips.
    pub fn linear(&self, mode: &str) -> f32 {
        if mode == "none" {
            return 1.0;
        }
        let album = mode == "album";
        let db = if album {
            self.album_gain.or(self.track_gain)
        } else {
            self.track_gain.or(self.album_gain)
        };
        let Some(db) = db else { return 1.0 };
        let peak = if album {
            self.album_peak.or(self.track_peak)
        } else {
            self.track_peak.or(self.album_peak)
        };
        let mut value = 10f64.powf(db as f64 / 20.0) as f32;
        if let Some(peak) = peak {
            if peak > 0.0 {
                value = value.min(1.0 / peak);
            }
        }
        value.clamp(0.05, 4.0)
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
/// A song in the library.
pub struct Track {
    /// Its id: the file's path (`r:<device>:<id>` for another device's song).
    pub id: String,
    /// Title, from the tags or else the file name.
    pub title: String,
    /// Artist, or "Unknown artist".
    pub artist: String,
    /// Album, or "Unknown album".
    pub album: String,
    /// Album artist; empty when the tags have none.
    pub album_artist: String,
    /// Track number, from the tags or else the start of the file name.
    pub track_number: u32,
    /// Disc number.
    pub disc_number: u32,
    /// Length in seconds.
    pub duration: f64,
    /// The file type: its extension in capitals.
    pub kind: String,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// ReplayGain tags.
    pub gain: ReplayGain,
    /// The folder the song sits in, used to keep albums with the same name apart.
    pub folder: String,
    /// When the file appeared, in seconds since 1970.
    #[serde(default)]
    pub added: u64,
    /// The file's size in bytes; 0 when it is not known (another device's song, from an older app).
    #[serde(default)]
    pub size: u64,
    /// Its genres, composers and year.
    #[serde(default, skip_serializing_if = "SongDetails::is_empty")]
    pub details: SongDetails,
}

#[derive(Clone, Serialize, Deserialize)]
/// A playlist: a name and song ids in order.
pub struct Playlist {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The song ids, in order.
    pub songs: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Cached {
    track: Track,
    size: u64,
    modified: u64,
    /// Which `READING` read it; 0 for the apps before there was one.
    #[serde(default)]
    reading: u32,
}

/// Goes up when more is read from a file than before, so that songs read by an older app are read once more. 1: genres, composers, year.
const READING: u32 = 1;

impl Cached {
    fn is_of(&self, size: u64, modified: u64) -> bool {
        self.reading == READING && self.size == size && self.modified == modified
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    folders: Vec<String>,
    #[serde(default)]
    playlists: Vec<Playlist>,
}

/// The music folders and playlists, and the songs found in the folders.
pub struct Library {
    dir: PathBuf,
    saved: Saved,
    /// Every song in the folders, sorted by title.
    pub songs: Vec<Track>,
    by_id: HashMap<String, usize>,
}

/// Writes a file so that it is either the old one or the new one, also when the app or the computer stops halfway.
fn write_whole(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let part = path.with_extension("part");
    let mut file = fs::File::create(&part)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&part, path)
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// A song from a file that was opened from outside ("Open with Xciter", a double-click): its tags, or the file name for a title. Its id is the
/// file's full path, like any song here. `None` when the path is not an audio file that can be read; it is not added to the library.
pub fn track_from_file(path: &Path) -> Option<Track> {
    let path = std::path::absolute(path).ok()?;
    (path.is_file() && is_audio(&path)).then(|| read(&path))
}

fn walk(folder: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with('.'))
            .unwrap_or(true)
        {
            continue;
        }
        if path.is_dir() {
            walk(&path, found);
        } else if is_audio(&path) {
            found.push(path);
        }
    }
}

/// "08 - In The End" or "1-08 War" give the track number; a year doesn't.
pub fn file_track_number(name: &str) -> u32 {
    let digits: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 3 {
        return 0;
    }
    let rest = &name[digits.len()..];
    let Some(next) = rest.chars().next() else {
        return 0;
    };
    if !" ._-".contains(next) {
        return 0;
    }
    if next == '-' {
        let second: String = rest[1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if second.len() == 2 {
            return second.parse().unwrap_or(0);
        }
    }
    digits.parse().unwrap_or(0)
}

fn read(path: &Path) -> Track {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string();
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_uppercase();
    let folder = path
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut track = Track {
        id: path.to_string_lossy().to_string(),
        title: stem.clone(),
        artist: "Unknown artist".into(),
        album: "Unknown album".into(),
        album_artist: String::new(),
        track_number: 0,
        disc_number: 0,
        duration: 0.0,
        kind: extension,
        sample_rate: 0,
        gain: ReplayGain::default(),
        folder,
        added: 0,
        size: fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        details: SongDetails::default(),
    };
    if let Ok(file) = FileTags::read(path) {
        let properties = file.tagged.properties();
        track.duration = properties.duration().as_secs_f64();
        track.sample_rate = properties.sample_rate().unwrap_or(0);
        track.details = SongDetails::of(&file);
        if let Some(tag) = file.tag() {
            let clean = |value: Option<std::borrow::Cow<str>>, fallback: &str| {
                value
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| fallback.to_string())
            };
            track.title = clean(tag.title(), &stem);
            track.artist = clean(tag.artist(), "Unknown artist");
            track.album = clean(tag.album(), "Unknown album");
            track.album_artist = tag
                .get_string(&ItemKey::AlbumArtist)
                .unwrap_or("")
                .trim()
                .to_string();
            track.track_number = tag.track().unwrap_or(0);
            track.disc_number = tag.disk().unwrap_or(0);
            track.gain.track_gain = tag
                .get_string(&ItemKey::ReplayGainTrackGain)
                .and_then(ReplayGain::number);
            track.gain.album_gain = tag
                .get_string(&ItemKey::ReplayGainAlbumGain)
                .and_then(ReplayGain::number);
            track.gain.track_peak = tag
                .get_string(&ItemKey::ReplayGainTrackPeak)
                .and_then(ReplayGain::number);
            track.gain.album_peak = tag
                .get_string(&ItemKey::ReplayGainAlbumPeak)
                .and_then(ReplayGain::number);
        }
    }
    if track.track_number == 0 {
        track.track_number = file_track_number(&stem);
    }
    track
}

impl Library {
    /// The library saved in `dir` (folders and playlists); it has no songs until `refresh` reads the folders.
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("library.json");
        let saved = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|_| {
                // Set aside, not overwritten: the playlists in it may still be saved by hand.
                let _ = fs::rename(&path, dir.join("library.unreadable.json"));
                Saved::default()
            }),
            Err(_) => Saved::default(),
        };
        Self {
            dir,
            saved,
            songs: Vec::new(),
            by_id: HashMap::new(),
        }
    }

    fn save(&self) {
        if let Ok(data) = serde_json::to_vec_pretty(&self.saved) {
            let _ = write_whole(&self.dir.join("library.json"), &data);
        }
    }
    /// The music folders.
    pub fn folders(&self) -> Vec<String> {
        self.saved.folders.clone()
    }
    /// The playlists.
    pub fn playlists(&self) -> Vec<Playlist> {
        self.saved.playlists.clone()
    }
    /// A song by id.
    pub fn track(&self, id: &str) -> Option<&Track> {
        self.by_id.get(id).map(|&at| &self.songs[at])
    }

    /// Adds a music folder (songs appear on the next `refresh`).
    pub fn add_folder(&mut self, folder: String) {
        if !self.saved.folders.contains(&folder) {
            self.saved.folders.push(folder);
            self.save();
        }
    }
    /// Removes a music folder (its songs go on the next `refresh`).
    pub fn remove_folder(&mut self, folder: &str) {
        self.saved.folders.retain(|f| f != folder);
        self.save();
    }

    /// Reads every folder again; files that haven't changed come from the cache.
    pub fn refresh(&mut self) {
        let cache_path = self.dir.join("songs.json");
        let cache: HashMap<String, Cached> = fs::read(&cache_path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        let mut paths = Vec::new();
        for folder in &self.saved.folders {
            walk(Path::new(folder), &mut paths);
        }
        paths.sort();
        paths.dedup();
        let read: Vec<(String, Cached)> = paths
            .par_iter()
            .filter_map(|path| {
                let meta = fs::metadata(path).ok()?;
                let modified = meta
                    .modified()
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()?
                    .as_secs();
                let id = path.to_string_lossy().to_string();
                let added = meta
                    .created()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(modified);
                let mut track = match cache.get(&id) {
                    Some(known) if known.is_of(meta.len(), modified) => known.track.clone(),
                    _ => self::read(path),
                };
                track.added = added;
                track.size = meta.len();
                Some((
                    id,
                    Cached {
                        track,
                        size: meta.len(),
                        modified,
                        reading: READING,
                    },
                ))
            })
            .collect();
        self.songs = read.iter().map(|(_, c)| c.track.clone()).collect();
        self.songs.sort_by_cached_key(|t| t.title.to_lowercase());
        self.by_id = self
            .songs
            .iter()
            .enumerate()
            .map(|(at, t)| (t.id.clone(), at))
            .collect();
        let next: HashMap<String, Cached> = read.into_iter().collect();
        if let Ok(data) = serde_json::to_vec(&next) {
            let _ = fs::write(cache_path, data);
        }
    }

    /// Makes an empty playlist and returns its id.
    pub fn create_playlist(&mut self, name: &str) -> String {
        let clean: String = name.trim().chars().take(80).collect();
        if let Some(found) = self
            .saved
            .playlists
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(&clean))
        {
            return found.id.clone();
        }
        let id = format!("{:x}", rand::random::<u64>());
        self.saved.playlists.push(Playlist {
            id: id.clone(),
            name: clean,
            songs: Vec::new(),
        });
        self.saved
            .playlists
            .sort_by_cached_key(|p| p.name.to_lowercase());
        self.save();
        id
    }
    /// Deletes a playlist.
    pub fn delete_playlist(&mut self, id: &str) {
        self.saved.playlists.retain(|p| p.id != id);
        self.save();
    }
    /// Renames a playlist.
    pub fn rename_playlist(&mut self, id: &str, name: &str) {
        let clean: String = name.trim().chars().take(80).collect();
        if clean.is_empty() {
            return;
        }
        if let Some(list) = self.saved.playlists.iter_mut().find(|p| p.id == id) {
            list.name = clean;
        }
        self.saved
            .playlists
            .sort_by_cached_key(|p| p.name.to_lowercase());
        self.save();
    }
    /// Adds a song to the end of a playlist.
    pub fn add_to_playlist(&mut self, id: &str, song: &str) {
        if let Some(list) = self.saved.playlists.iter_mut().find(|p| p.id == id) {
            if !list.songs.iter().any(|s| s == song) {
                list.songs.push(song.to_string());
                self.save();
            }
        }
    }
    /// Removes a song from a playlist.
    pub fn remove_from_playlist(&mut self, id: &str, song: &str) {
        if let Some(list) = self.saved.playlists.iter_mut().find(|p| p.id == id) {
            list.songs.retain(|s| s != song);
            self.save();
        }
    }
    /// Moves a song within a playlist to where another of its songs is. They are named, not counted: a playlist also holds songs that
    /// are not shown now (an unplugged drive, a paired computer that is off), and those stay in it.
    pub fn move_in_playlist(&mut self, id: &str, song: &str, place_of: &str) {
        if let Some(list) = self.saved.playlists.iter_mut().find(|p| p.id == id) {
            let at = |wanted: &str| list.songs.iter().position(|s| s == wanted);
            let (Some(from), Some(to)) = (at(song), at(place_of)) else {
                return;
            };
            if from == to {
                return;
            }
            let moved = list.songs.remove(from);
            list.songs.insert(to, moved);
            self.save();
        }
    }
}

/// The folder's cover picture: one with a telling name, or else its only picture.
fn cover_file(folder: &Path) -> Option<PathBuf> {
    let images: Vec<PathBuf> = fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| ["jpg", "jpeg", "png"].contains(&e.to_lowercase().as_str()))
                .unwrap_or(false)
        })
        .collect();
    for word in ["cover", "folder", "front", "album"] {
        if let Some(found) = images.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_lowercase().contains(word))
                .unwrap_or(false)
        }) {
            return Some(found.clone());
        }
    }
    if images.len() == 1 {
        images.into_iter().next()
    } else {
        None
    }
}

/// A small album cover as a data address, or nothing when the song has none.
pub fn artwork(path: &str, pixels: u32) -> Option<String> {
    let bytes = artwork_bytes(path, pixels)?;
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// A small album cover as JPEG.
pub fn artwork_bytes(path: &str, pixels: u32) -> Option<Vec<u8>> {
    let path = Path::new(path);
    let embedded = lofty::read_from_path(path).ok().and_then(|tagged| {
        let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
        tag.pictures().first().map(|p| p.data().to_vec())
    });
    let data = embedded.or_else(|| {
        let parent = path.parent()?;
        for place in [
            parent.to_path_buf(),
            parent.join("Covers"),
            parent.join("Cover"),
            parent.join("Artwork"),
            parent.join("Scans"),
        ] {
            if let Some(file) = cover_file(&place) {
                return fs::read(file).ok();
            }
        }
        None
    })?;
    let image = image::load_from_memory(&data)
        .ok()?
        .thumbnail(pixels, pixels)
        .to_rgb8();
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Jpeg).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    /// A short mono 16-bit WAV, written to a fresh folder: the smallest real audio file.
    pub(crate) fn tone_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xciter-library-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("a temp folder");
        let rate = 8000u32;
        let samples: Vec<u8> = (0..rate)
            .flat_map(|i| (((i as f32 * 0.2).sin() * 8000.0) as i16).to_le_bytes())
            .collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        wav.extend_from_slice(&samples);
        let path = dir.join(name);
        fs::write(&path, wav).expect("a file");
        path
    }

    #[test]
    fn an_opened_file_is_read_with_its_file_name_as_the_title() {
        let path = tone_file("Opened tone.wav");
        let track = track_from_file(&path).expect("an audio file that can be read");
        assert_eq!(track.title, "Opened tone");
        assert_eq!(track.artist, "Unknown artist");
        assert_eq!(track.kind, "WAV");
        assert_eq!(track.sample_rate, 8000);
        assert!((track.duration - 1.0).abs() < 0.01, "about a second long");
        assert!(
            std::path::Path::new(&track.id).is_absolute(),
            "its id is the full path"
        );
    }

    #[test]
    fn an_opened_file_that_is_missing_is_refused() {
        let path = tone_file("gone.wav");
        fs::remove_file(&path).expect("remove");
        assert!(track_from_file(&path).is_none());
    }

    #[test]
    fn an_opened_file_that_is_not_audio_is_refused() {
        let path = tone_file("notes.txt");
        assert!(track_from_file(&path).is_none());
    }

    #[test]
    fn an_opened_folder_is_refused() {
        let path = tone_file("inside.wav");
        let folder = path.parent().expect("a folder").join("album.wav");
        fs::create_dir_all(&folder).expect("a folder named like a song");
        assert!(track_from_file(&folder).is_none());
    }

    /// A library with a playlist of these songs. Only `here` is a file that was found.
    fn library_with(name: &str, songs: &[&str]) -> (Library, String) {
        let file = tone_file(&format!("{name}.wav"));
        let folder = file.parent().expect("a folder").to_path_buf();
        let mut library = Library::new(folder.join("data"));
        library.add_folder(folder.to_string_lossy().to_string());
        library.refresh();
        let list = library.create_playlist("Road");
        library.add_to_playlist(&list, &file.to_string_lossy());
        for song in songs {
            library.add_to_playlist(&list, song);
        }
        (library, list)
    }

    #[test]
    fn moving_a_song_keeps_the_songs_that_are_not_here_now() {
        let (mut library, list) = library_with(
            "move",
            &["/unplugged/a.mp3", "r:other:1", "/unplugged/b.mp3"],
        );
        let here = library.songs[0].id.clone();
        library.move_in_playlist(&list, "r:other:1", &here);
        assert_eq!(
            library.playlists()[0].songs,
            ["r:other:1", &here, "/unplugged/a.mp3", "/unplugged/b.mp3"]
        );
        library.move_in_playlist(&list, &here, "/unplugged/b.mp3");
        assert_eq!(
            library.playlists()[0].songs,
            ["r:other:1", "/unplugged/a.mp3", "/unplugged/b.mp3", &here]
        );
        library.move_in_playlist(&list, "not in it", &here);
        assert_eq!(library.playlists()[0].songs.len(), 4);
    }

    #[test]
    fn a_song_knows_its_size_also_when_an_older_app_read_it() {
        let (mut library, _) = library_with("size", &[]);
        let real = fs::metadata(&library.songs[0].id).expect("the file").len();
        assert_eq!(library.songs[0].size, real);
        // What an older app saved about its songs has no size in the song itself.
        let cache = library.dir.join("songs.json");
        let mut saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&cache).expect("a cache")).expect("json");
        for song in saved.as_object_mut().expect("songs").values_mut() {
            song["track"]
                .as_object_mut()
                .expect("a song")
                .remove("size");
        }
        fs::write(&cache, saved.to_string()).expect("write");
        library.refresh();
        assert_eq!(library.songs[0].size, real);
    }

    /// A tone with an ID3 tag in it, as other programs write one into a WAV.
    fn tagged_file(name: &str, frames: &[(&str, &str)]) -> PathBuf {
        let path = tone_file(name);
        let mut tag = Vec::new();
        for (id, text) in frames {
            tag.extend_from_slice(id.as_bytes());
            tag.extend_from_slice(&(text.len() as u32 + 1).to_be_bytes());
            tag.extend_from_slice(&[0, 0, 3]); // no flags, UTF-8
            tag.extend_from_slice(text.as_bytes());
        }
        let mut chunk = b"ID3\x04\0\0\0\0".to_vec();
        chunk.extend_from_slice(&[(tag.len() >> 7) as u8, (tag.len() & 0x7f) as u8]);
        chunk.extend_from_slice(&tag);
        chunk.resize(chunk.len().next_multiple_of(2), 0);
        let mut wav = fs::read(&path).expect("the tone");
        wav.extend_from_slice(b"id3 ");
        wav.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        wav.extend_from_slice(&chunk);
        let size = (wav.len() as u32 - 8).to_le_bytes();
        wav[4..8].copy_from_slice(&size);
        fs::write(&path, wav).expect("a file");
        path
    }

    #[test]
    fn genres_composers_and_the_year_come_from_the_file() {
        let path = tagged_file(
            "details.wav",
            &[
                ("TCON", "(4)Eurodisco\0(Live); jazz"),
                ("TCOM", "Bach, J.S.\0Pärt"),
                ("TDRC", "1964-05-01"),
            ],
        );
        let details = track_from_file(&path).expect("a song").details;
        assert_eq!(details.genres, ["Eurodisco", "(Live)", "jazz"]);
        assert_eq!(details.composers, ["Bach, J.S.", "Pärt"]);
        assert_eq!(details.year, 1964);
        let none = track_from_file(&tone_file("plain.wav")).expect("a song");
        assert!(none.details.is_empty());
    }

    #[test]
    fn songs_an_older_app_read_are_read_once_more_and_then_never_again() {
        let path = tagged_file("once.wav", &[("TCON", "Jazz")]);
        let folder = path.parent().expect("a folder").to_path_buf();
        let mut library = Library::new(folder.join("data"));
        library.add_folder(folder.to_string_lossy().to_string());
        library.refresh();
        let list = library.create_playlist("Road");
        library.add_to_playlist(&list, &path.to_string_lossy());

        let cache = library.dir.join("songs.json");
        let change = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut saved: serde_json::Value =
                serde_json::from_slice(&fs::read(&cache).expect("a cache")).expect("json");
            for song in saved.as_object_mut().expect("songs").values_mut() {
                change(song);
            }
            fs::write(&cache, saved.to_string()).expect("write");
        };
        // As an older app left it.
        change(&|song| {
            song.as_object_mut().expect("a song").remove("reading");
            song["track"]
                .as_object_mut()
                .expect("a song")
                .remove("details");
        });
        library.refresh();
        assert_eq!(library.songs[0].details.genres, ["Jazz"]);
        assert_eq!(library.songs[0].id, path.to_string_lossy());
        assert_eq!(library.playlists()[0].songs, [path.to_string_lossy()]);

        // A word that is only in the saved list stays: the file was not read again.
        change(&|song| song["track"]["details"]["genres"] = serde_json::json!(["Saved"]));
        library.refresh();
        assert_eq!(library.songs[0].details.genres, ["Saved"]);
    }

    #[test]
    fn playlists_that_cannot_be_read_are_set_aside() {
        let (library, _) = library_with("broken", &[]);
        let dir = library.dir.clone();
        assert!(!dir.join("library.part").exists(), "nothing is left over");
        assert_eq!(Library::new(dir.clone()).playlists().len(), 1);
        fs::write(dir.join("library.json"), b"{ \"folders\": [").expect("write");
        let mut again = Library::new(dir.clone());
        assert!(again.playlists().is_empty());
        again.create_playlist("New");
        assert_eq!(
            fs::read(dir.join("library.unreadable.json")).expect("the old file"),
            b"{ \"folders\": ["
        );
    }

    #[test]
    fn track_numbers_from_file_names() {
        assert_eq!(file_track_number("08 - In The End"), 8);
        assert_eq!(file_track_number("1-08 War"), 8);
        assert_eq!(file_track_number("2010 - Time For Annihilation"), 0);
        assert_eq!(file_track_number("goodnight"), 0);
    }
    #[test]
    fn replay_gain_follows_the_mode() {
        let g = ReplayGain {
            track_gain: ReplayGain::number("-6.02 dB"),
            album_gain: ReplayGain::number("+6.02 dB"),
            album_peak: Some(0.8),
            track_peak: None,
        };
        assert_eq!(g.linear("none"), 1.0);
        assert!((g.linear("track") - 0.5).abs() < 0.01);
        assert!((g.linear("album") - 1.25).abs() < 0.01);
    }
}

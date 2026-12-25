//! What an audio file says about itself: [`Metadata`].

use std::io::Cursor;
use std::time::Duration;

use symphonia::core::formats::TrackType;
use symphonia::core::meta::{MetadataRevision, StandardTag, Tag};

use super::decode::{length, probe};
use super::{InputError, OggOpus, OpusSource};

/// The most characters taken of a title or a name.
const LONGEST: usize = 256;

/// Title, artist, album and length of an audio file, from its tags: ID3 in
/// MP3 files, Vorbis comments in FLAC, Ogg Vorbis and Ogg Opus files,
/// iTunes tags in `.m4a` files and the info list of WAV files.
///
/// What a file does not say is `None`. The texts come from whoever made the
/// file, so do not trust them. They have no control characters and at most
/// 256 characters, but can contain Markdown.
///
/// # Examples
///
/// ```no_run
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_voice::input::Metadata;
///
/// let about = Metadata::read(std::fs::read("song.mp3")?)?;
/// if let (Some(title), Some(artist)) = (&about.title, &about.artist) {
///     println!("{title} by {artist}");
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Metadata {
    /// The title of the song.
    pub title: Option<String>,
    /// Who made it; several artists are separated by commas.
    pub artist: Option<String>,
    /// The album it is from.
    pub album: Option<String>,
    /// How long it plays.
    pub duration: Option<Duration>,
}

impl Metadata {
    /// Reads the tags of the audio file `data`, in every format
    /// [`Input::bytes`](super::Input::bytes) plays. Nothing is decoded, but
    /// it takes a moment of CPU time; for files from users, run it on a
    /// blocking thread, as [`Song::open_file`](crate::Song::open_file) and
    /// its siblings do.
    ///
    /// # Errors
    ///
    /// [`InputError`] when `data` is no audio file of a known format.
    pub fn read(data: impl AsRef<[u8]> + Send + Sync + 'static) -> Result<Self, InputError> {
        // The general reader does not know how long Opus files are.
        let opus = super::ogg::is_opus(data.as_ref())
            .then(|| OggOpus::new(data.as_ref()))
            .transpose()?;
        let mut format = probe(Box::new(Cursor::new(data)))?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| InputError::new("the file has no audio that can be played"))?;
        let duration = match opus {
            Some(opus) => opus.duration(),
            None => length(track),
        };
        let mut about = Self {
            duration,
            ..Self::default()
        };
        let mut log = format.metadata();
        while let Some(revision) = log.current() {
            about.add(revision);
            if log.pop().is_none() {
                break;
            }
        }
        Ok(about)
    }

    fn add(&mut self, revision: &MetadataRevision) {
        let mut found = Self::default();
        let mut album_artist = None;
        let tracks = revision.per_track.iter().map(|track| &track.metadata);
        for tag in std::iter::once(&revision.media)
            .chain(tracks)
            .flat_map(|container| &container.tags)
        {
            let Tag { std: Some(tag), .. } = tag else {
                continue;
            };
            match tag {
                StandardTag::TrackTitle(text) if found.title.is_none() => {
                    found.title = clean(text);
                }
                StandardTag::Album(text) if found.album.is_none() => found.album = clean(text),
                StandardTag::AlbumArtist(text) => album_artist = clean(text),
                StandardTag::Artist(text) => {
                    found.artist = match (found.artist.take(), clean(text)) {
                        (Some(first), Some(next)) => clean(&format!("{first}, {next}")),
                        (first, next) => first.or(next),
                    };
                }
                _ => {}
            }
        }
        // MP3 files can have two kinds of tags, of which the old one cuts
        // everything off after 30 characters.
        longer(&mut self.title, found.title);
        longer(&mut self.artist, found.artist.or(album_artist));
        longer(&mut self.album, found.album);
    }
}

fn longer(text: &mut Option<String>, other: Option<String>) {
    if other.as_ref().map(String::len) > text.as_ref().map(String::len) {
        *text = other;
    }
}

/// The text without control characters, shortened; `None` when nothing is
/// left.
fn clean(text: &str) -> Option<String> {
    let text: String = text
        .chars()
        .filter(|character| !character.is_control())
        .take(LONGEST)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_format_tells_its_title_artist_and_length() {
        let files: [(&str, &[u8]); 5] = [
            ("mp3", include_bytes!("testdata/tagged.mp3")),
            ("m4a", include_bytes!("testdata/tagged.m4a")),
            ("flac", include_bytes!("testdata/tagged.flac")),
            ("vorbis", include_bytes!("testdata/tagged.ogg")),
            ("opus", include_bytes!("testdata/tagged.opus")),
        ];
        for (name, file) in files {
            let about = Metadata::read(file).unwrap();
            assert_eq!(about.title.as_deref(), Some("Über den Wolken"), "{name}");
            assert_eq!(about.artist.as_deref(), Some("Test Tone"), "{name}");
            assert_eq!(about.album.as_deref(), Some("Tones"), "{name}");
            let length = about.duration.unwrap().as_secs_f64();
            assert!((0.99..1.08).contains(&length), "{name}: {length} s");
        }
    }

    #[test]
    fn files_without_tags_have_none_and_others_are_refused() {
        let about = Metadata::read(include_bytes!("testdata/tone.flac")).unwrap();
        assert_eq!((about.title, about.artist), (None, None));
        assert!(about.duration.is_some());
        assert!(Metadata::read(b"no audio".as_slice()).is_err());
        assert!(Metadata::read(b"OggS".as_slice()).is_err());
    }

    #[test]
    fn texts_are_cleaned_and_the_longer_one_wins() {
        assert_eq!(clean(" a\nb\u{0} ").as_deref(), Some("ab"));
        assert_eq!(clean(" \u{7} "), None);
        assert_eq!(clean(&"ü".repeat(999)).unwrap().chars().count(), LONGEST);
        let mut title = Some("Cut o".to_owned());
        longer(&mut title, Some("Cut off".to_owned()));
        longer(&mut title, None);
        assert_eq!(title.as_deref(), Some("Cut off"));
    }
}

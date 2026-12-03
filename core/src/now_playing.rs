//! What the system's media controls show and ask for: Now Playing and the media keys on macOS, the media flyout on Windows, MPRIS (the
//! desktop's media widget and `playerctl`) on Linux. The window itself talks to the OS through a small layer in the `app` crate; everything
//! that can be decided without the OS is here, so it is tested.

use crate::player::State;

/// What the system shows: the song and where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    /// The song's id (its path), to tell one song from another.
    pub id: String,
    /// The title as the window shows it.
    pub title: String,
    /// The artist as the window shows it.
    pub artist: String,
    /// The album as the window shows it.
    pub album: String,
    /// The length of the song, in seconds.
    pub duration: f64,
    /// Where in the song it is, in seconds.
    pub position: f64,
    /// Whether it is playing (else paused).
    pub playing: bool,
}

impl NowPlaying {
    /// The state as the system shows it; `None` when nothing is queued (the system then shows nothing playing).
    pub fn from_state(state: &State) -> Option<Self> {
        let track = state.current.as_ref()?;
        Some(Self {
            id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration: state.duration,
            position: state.seconds,
            playing: state.playing,
        })
    }
}

/// Something the system asked for with a media key, the lock screen's or flyout's buttons, or another app.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RemoteCommand {
    /// Play, if not already playing.
    Play,
    /// Pause, if playing.
    Pause,
    /// Play or pause.
    Toggle,
    /// Stop: the song stays queued, paused.
    Stop,
    /// The next song.
    Next,
    /// The previous song (or the start of this one, as the player decides).
    Previous,
    /// Jump to this many seconds into the song.
    SeekTo(f64),
    /// Move this many seconds forward (positive) or back (negative).
    SeekBy(f64),
}

/// What has to be sent to the system after a look at the player.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Update {
    /// The song's names, length or cover changed (or there is no song now).
    pub metadata: bool,
    /// Playing, paused or the place in the song changed in a way the system cannot work out for itself.
    pub playback: bool,
}

/// A place that differs from where the system would have worked it out to be by more than this is a jump (a seek), in seconds.
const JUMP: f64 = 1.5;

/// Compares what was last sent (and how many seconds ago) with what the player says now. The system carries on counting the position while
/// playing, so a steady song needs nothing sent; a change of song, of playing or paused, or a jump in the position does.
pub fn update_needed(
    sent: Option<&NowPlaying>,
    seconds_since: f64,
    now: Option<&NowPlaying>,
) -> Update {
    match (sent, now) {
        (None, None) => Update::default(),
        (None, Some(_)) | (Some(_), None) => Update {
            metadata: true,
            playback: true,
        },
        (Some(before), Some(after)) => {
            let other_song = before.id != after.id
                || before.title != after.title
                || before.artist != after.artist
                || before.album != after.album
                || (before.duration - after.duration).abs() > 0.5;
            let expected = before.position
                + if before.playing {
                    seconds_since.max(0.0)
                } else {
                    0.0
                };
            Update {
                metadata: other_song,
                playback: other_song
                    || before.playing != after.playing
                    || (after.position - expected).abs() > JUMP,
            }
        }
    }
}

/// Where a relative seek lands: kept inside the song, and at the start when its length is not known.
pub fn seek_target(position: f64, duration: f64, by: f64) -> f64 {
    if duration <= 0.0 || !position.is_finite() || !by.is_finite() {
        return 0.0;
    }
    (position + by).clamp(0.0, duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str, position: f64, playing: bool) -> NowPlaying {
        NowPlaying {
            id: id.into(),
            title: "Title".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration: 200.0,
            position,
            playing,
        }
    }

    #[test]
    fn nothing_queued_shows_nothing_and_sends_nothing() {
        assert_eq!(update_needed(None, 1.0, None), Update::default());
    }

    #[test]
    fn a_song_appearing_or_going_away_updates_everything() {
        let both = Update {
            metadata: true,
            playback: true,
        };
        assert_eq!(update_needed(None, 0.0, Some(&song("a", 0.0, true))), both);
        assert_eq!(update_needed(Some(&song("a", 5.0, true)), 1.0, None), both);
    }

    #[test]
    fn a_steady_song_needs_nothing_because_the_system_counts_on() {
        let sent = song("a", 10.0, true);
        let now = song("a", 12.0, true);
        assert_eq!(
            update_needed(Some(&sent), 2.0, Some(&now)),
            Update::default()
        );
    }

    #[test]
    fn a_paused_song_that_has_not_moved_needs_nothing() {
        let sent = song("a", 10.0, false);
        assert_eq!(
            update_needed(Some(&sent), 30.0, Some(&song("a", 10.0, false))),
            Update::default()
        );
    }

    #[test]
    fn pausing_or_playing_updates_the_playback_only() {
        let sent = song("a", 10.0, true);
        let paused = song("a", 11.0, false);
        assert_eq!(
            update_needed(Some(&sent), 1.0, Some(&paused)),
            Update {
                metadata: false,
                playback: true
            }
        );
    }

    #[test]
    fn a_seek_is_a_jump_in_the_position() {
        let sent = song("a", 10.0, true);
        let jumped = song("a", 90.0, true);
        assert_eq!(
            update_needed(Some(&sent), 1.0, Some(&jumped)),
            Update {
                metadata: false,
                playback: true
            }
        );
        // Back to the start while paused counts as one too.
        let paused = song("a", 100.0, false);
        assert!(update_needed(Some(&paused), 5.0, Some(&song("a", 0.0, false))).playback);
    }

    #[test]
    fn another_song_updates_everything_even_at_the_same_place() {
        let both = Update {
            metadata: true,
            playback: true,
        };
        assert_eq!(
            update_needed(
                Some(&song("a", 3.0, true)),
                1.0,
                Some(&song("b", 4.0, true))
            ),
            both
        );
        let mut renamed = song("a", 4.0, true);
        renamed.title = "Other".into();
        assert_eq!(
            update_needed(Some(&song("a", 3.0, true)), 1.0, Some(&renamed)),
            both
        );
    }

    #[test]
    fn a_relative_seek_stays_inside_the_song() {
        assert_eq!(seek_target(100.0, 200.0, 10.0), 110.0);
        assert_eq!(seek_target(100.0, 200.0, -30.0), 70.0);
        assert_eq!(seek_target(5.0, 200.0, -30.0), 0.0);
        assert_eq!(seek_target(195.0, 200.0, 30.0), 200.0);
    }

    #[test]
    fn a_relative_seek_without_a_length_or_with_nonsense_goes_to_the_start() {
        assert_eq!(seek_target(10.0, 0.0, 5.0), 0.0);
        assert_eq!(seek_target(f64::NAN, 200.0, 5.0), 0.0);
        assert_eq!(seek_target(10.0, 200.0, f64::INFINITY), 0.0);
    }
}

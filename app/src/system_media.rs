//! The system's media controls: Now Playing and the media keys on macOS, the media flyout and keys on Windows, MPRIS on Linux (the desktop's
//! media widget, `playerctl`, headphone buttons through the desktop). What is shown and what is asked for is decided in
//! `xciter_core::now_playing`; this file only talks to the system through `souvlaki`.
//!
//! It is best effort: if the system refuses (no D-Bus session, an old Windows), Xciter plays as before without them.

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use xciter_core::now_playing::{update_needed, NowPlaying, RemoteCommand};
use xciter_core::player::Player;
use xciter_core::sync::lock;

/// How often the player is looked at. Cheap: the window asks twice as often.
const LOOK_EVERY: Duration = Duration::from_millis(400);

/// Starts the system media controls on a thread of their own. `window` is the window's handle on Windows (the media flyout needs it) and
/// unused elsewhere; it travels as a number because a raw pointer cannot cross threads.
pub fn start(handle: AppHandle, player: Arc<Mutex<Player>>, window: Option<usize>) {
    let spawned = std::thread::Builder::new()
        .name("xciter-media".into())
        .spawn(move || run(handle, player, window));
    if let Err(error) = spawned {
        eprintln!("Xciter: the system media controls could not start: {error}");
    }
}

fn run(handle: AppHandle, player: Arc<Mutex<Player>>, window: Option<usize>) {
    let config = PlatformConfig {
        dbus_name: "xciter",
        display_name: "Xciter",
        hwnd: window.map(|number| number as *mut std::ffi::c_void),
    };
    let mut controls = match MediaControls::new(config) {
        Ok(controls) => controls,
        Err(error) => {
            eprintln!("Xciter: the system media controls are not available: {error:?}");
            return;
        }
    };
    let asked = {
        let (handle, player) = (handle.clone(), player.clone());
        controls.attach(move |event| answer(&handle, &player, event))
    };
    if let Err(error) = asked {
        eprintln!("Xciter: the system media controls could not listen: {error:?}");
        return;
    }
    let covers = handle.path().app_cache_dir().ok();
    let mut sent: Option<(NowPlaying, Instant)> = None;
    let mut cover: Option<PathBuf> = None;
    loop {
        std::thread::sleep(LOOK_EVERY);
        let now = {
            let mut player = lock(&player);
            NowPlaying::from_state(&player.state())
        };
        let seconds = sent
            .as_ref()
            .map(|(_, at)| at.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        let update = update_needed(sent.as_ref().map(|(song, _)| song), seconds, now.as_ref());
        if update.metadata {
            match &now {
                Some(song) => {
                    // The cover is a file the system can read: its name changes with the song, so no system keeps showing the last one.
                    let fresh = covers
                        .as_ref()
                        .and_then(|folder| write_cover(folder, &song.id));
                    let address = fresh
                        .as_ref()
                        .map(|path| format!("file://{}", path.to_string_lossy()));
                    let _ = controls.set_metadata(MediaMetadata {
                        title: Some(&song.title),
                        artist: Some(&song.artist),
                        album: Some(&song.album),
                        cover_url: address.as_deref(),
                        duration: Some(Duration::from_secs_f64(song.duration.max(0.0))),
                    });
                    if let Some(old) = std::mem::replace(&mut cover, fresh) {
                        let _ = std::fs::remove_file(old);
                    }
                }
                None => {
                    let _ = controls.set_metadata(MediaMetadata::default());
                    if let Some(old) = cover.take() {
                        let _ = std::fs::remove_file(old);
                    }
                }
            }
        }
        if update.playback {
            let playback = match &now {
                None => MediaPlayback::Stopped,
                Some(song) => {
                    let progress = Some(MediaPosition(Duration::from_secs_f64(
                        song.position.max(0.0),
                    )));
                    if song.playing {
                        MediaPlayback::Playing { progress }
                    } else {
                        MediaPlayback::Paused { progress }
                    }
                }
            };
            let _ = controls.set_playback(playback);
        }
        if update.metadata || update.playback {
            sent = now.map(|song| (song, Instant::now()));
        }
    }
}

/// Does what a media key or the system's buttons asked for, and tells the window.
fn answer(handle: &AppHandle, player: &Arc<Mutex<Player>>, event: MediaControlEvent) {
    let command = match event {
        MediaControlEvent::Play => RemoteCommand::Play,
        MediaControlEvent::Pause => RemoteCommand::Pause,
        MediaControlEvent::Toggle => RemoteCommand::Toggle,
        MediaControlEvent::Stop => RemoteCommand::Stop,
        MediaControlEvent::Next => RemoteCommand::Next,
        MediaControlEvent::Previous => RemoteCommand::Previous,
        MediaControlEvent::SetPosition(MediaPosition(at)) => {
            RemoteCommand::SeekTo(at.as_secs_f64())
        }
        MediaControlEvent::SeekBy(direction, by) => {
            RemoteCommand::SeekBy(signed(direction, by.as_secs_f64()))
        }
        // "Seek an undetermined amount": ten seconds, as players do.
        MediaControlEvent::Seek(direction) => RemoteCommand::SeekBy(signed(direction, 10.0)),
        MediaControlEvent::Raise => {
            if let Some(window) = handle.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            return;
        }
        // Volume, shuffle, opening an address and quitting are not asked for through the media controls.
        _ => return,
    };
    lock(player).run_remote(command);
    let _ = handle.emit("changed", ());
}

fn signed(direction: SeekDirection, seconds: f64) -> f64 {
    match direction {
        SeekDirection::Forward => seconds,
        SeekDirection::Backward => -seconds,
    }
}

/// The song's cover as a small JPEG in the cache folder; `None` for a song without one or one from another device.
fn write_cover(folder: &std::path::Path, id: &str) -> Option<PathBuf> {
    if xciter_core::remote::is_remote(id) {
        return None;
    }
    let bytes = xciter_core::library::artwork_bytes(id, 600)?;
    std::fs::create_dir_all(folder).ok()?;
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    let path = folder.join(format!("cover-{:016x}.jpg", hasher.finish()));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

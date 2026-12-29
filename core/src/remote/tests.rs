use super::*;
use crate::library::Playlist;
use crate::share::{served_id, PairRequest, Share};
use std::sync::mpsc::channel;
use std::time::Instant;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xciter-remote-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

struct Pair {
    host: Share,
    remote: Arc<Remote>,
    requests: std::sync::mpsc::Receiver<PairRequest>,
    music: PathBuf,
    host_id: String,
}

/// A sharing computer with one song, and a client that has found it.
fn setup(name: &str) -> Pair {
    let (asked, requests) = channel();
    let asked = Mutex::new(asked);
    let host_dir = temp(&format!("{name}-host"));
    let music = host_dir.join("Song One.mp3");
    fs::write(&music, b"not really an mp3, but bytes all the same").unwrap();
    let host = Share::start(host_dir.clone(), "Test host".into(), true, move |request| {
        let _ = lock(&asked).send(request);
    })
    .expect("share");
    host.set_library(
        &[Track {
            id: music.to_string_lossy().to_string(),
            title: "Song One".into(),
            artist: "Somebody".into(),
            album: "An album".into(),
            album_artist: "Somebody".into(),
            track_number: 3,
            disc_number: 1,
            duration: 12.5,
            kind: "MP3".into(),
            sample_rate: 44100,
            gain: ReplayGain::default(),
            folder: String::new(),
            added: 0,
            size: 41,
            details: Default::default(),
        }],
        &[Playlist {
            id: "road".into(),
            name: "Road".into(),
            // The second entry is a third device's song, and the third one's file cannot be found now.
            songs: vec![
                music.to_string_lossy().to_string(),
                "r:other:1".into(),
                "/unplugged/gone.mp3".into(),
            ],
        }],
    );
    let remote = Remote::new(
        temp(&format!("{name}-client")),
        "client-id".into(),
        "Test client".into(),
        || {},
    );
    let host_id = host.host_id();
    remote.add_nearby(
        &host_id,
        "Test host",
        vec![(Ipv4Addr::LOCALHOST, host.port())],
    );
    Pair {
        host,
        remote,
        requests,
        music,
        host_id,
    }
}

#[test]
fn pairs_reads_the_library_and_plays_a_song_from_another_computer() {
    let p = setup("flow");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    assert_eq!(request.name, "Test client");
    // Both sides show the same code: the person can tell nobody is in the middle.
    let shown = wait("the code", || match p.remote.pairing() {
        Some(Pairing::Confirm { code, .. }) => Some(code),
        _ => None,
    });
    assert_eq!(shown, request.code);
    p.host.respond(&request.id, true);
    wait("pairing to finish", || {
        matches!(p.remote.pairing(), Some(Pairing::Done { .. })).then_some(())
    });
    let tracks = wait("the library", || {
        Some(p.remote.tracks()).filter(|t| !t.is_empty())
    });
    let song = &tracks[0];
    assert_eq!(
        (
            song.title.as_str(),
            song.artist.as_str(),
            song.track_number,
            song.duration
        ),
        ("Song One", "Somebody", 3, 12.5)
    );
    assert!(is_remote(&song.id) && p.remote.find_for_test(&song.id));
    // The song is copied here the first time it is wanted, and the player is told.
    let (events, ready) = channel();
    p.remote.set_events(events);
    assert!(!p.remote.is_cached(&song.id));
    p.remote.fetch(vec![song.id.clone()]);
    match ready
        .recv_timeout(Duration::from_secs(10))
        .expect("an event")
    {
        Event::Fetched(id) => assert_eq!(id, song.id),
        _ => panic!("the song could not be fetched"),
    }
    assert_eq!(
        fs::read(p.remote.path_of(&song.id).unwrap()).unwrap(),
        fs::read(&p.music).unwrap()
    );
    assert!(p
        .remote
        .path_of(&song.id)
        .unwrap()
        .to_string_lossy()
        .ends_with(".mp3"));
    // A restart remembers the pairing and the songs.
    let again = Remote::new(
        p.remote.dir.clone(),
        "client-id".into(),
        "Test client".into(),
        || {},
    );
    assert_eq!(again.view()["paired"].as_array().unwrap().len(), 1);
}

#[test]
fn a_declined_pairing_says_so_and_pairs_nothing() {
    let p = setup("declined");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    p.host.respond(&request.id, false);
    let message = wait("the refusal", || match p.remote.pairing() {
        Some(Pairing::Failed { message, .. }) => Some(message),
        _ => None,
    });
    assert!(message.contains("didn't allow"), "{message}");
    assert!(p.remote.view()["paired"].as_array().unwrap().is_empty());
}

#[test]
fn a_paired_device_reads_the_playlists_by_the_served_song_ids() {
    let p = setup("playlists");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    p.host.respond(&request.id, true);
    let tracks = wait("the library", || {
        Some(p.remote.tracks()).filter(|t| !t.is_empty())
    });
    let body = p.remote.get(&p.host_id, "/playlists").expect("playlists");
    let lists: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let served = tracks[0].id.rsplit(':').next().unwrap();
    // The missing song is still an entry, so a device can tell it from one that was taken out. The third device's song is not.
    let missing = served_id("/unplugged/gone.mp3");
    assert_eq!(
        lists,
        serde_json::json!([{ "id": "road", "name": "Road", "songs": [served, missing] }])
    );
    let info = p.remote.get(&p.host_id, "/info").expect("info");
    let info: serde_json::Value = serde_json::from_slice(&info).unwrap();
    assert_eq!(info["playlists"], 2);
}

#[test]
fn a_song_is_sent_with_its_size_and_a_missing_file_is_said_to_be_missing() {
    let p = setup("missing-file");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    p.host.respond(&request.id, true);
    let tracks = wait("the library", || {
        Some(p.remote.tracks()).filter(|t| !t.is_empty())
    });
    assert_eq!(tracks[0].size, fs::metadata(&p.music).unwrap().len());
    let served = tracks[0].id.rsplit(':').next().unwrap();
    let path = format!("/file/{served}");
    assert!(p.remote.get(&p.host_id, &path).is_ok());
    fs::remove_file(&p.music).unwrap();
    match p.remote.get(&p.host_id, &path) {
        Err(RemoteError::Request(why)) => {
            assert!(matches!(*why, ureq::Error::Status(404, _)), "{why:?}")
        }
        other => panic!("expected 404, got {other:?}"),
    }
}

#[test]
fn a_computer_that_removed_this_one_is_forgotten() {
    let p = setup("unpaired");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    p.host.respond(&request.id, true);
    wait("the library", || {
        Some(p.remote.tracks()).filter(|t| !t.is_empty())
    });
    p.host.forget(&request.id);
    assert!(p.remote.get(&p.host_id, "/library").is_err());
    assert!(
        p.remote.view()["paired"].as_array().unwrap().is_empty(),
        "the pairing is dropped when the host no longer knows this computer"
    );
}

#[test]
fn unpairing_here_takes_this_computer_off_the_hosts_list() {
    let p = setup("unpair");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    p.host.respond(&request.id, true);
    wait("the library", || {
        Some(p.remote.tracks()).filter(|t| !t.is_empty())
    });
    assert_eq!(p.host.devices().len(), 1);
    p.remote.unpair(&p.host_id);
    assert!(p.remote.view()["paired"].as_array().unwrap().is_empty());
    wait("the host to drop this computer", || {
        p.host.devices().is_empty().then_some(())
    });
}

#[test]
fn unpairing_tells_a_computer_that_is_seen_but_not_yet_connected_to() {
    let p = setup("unpair-seen");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    p.host.respond(&request.id, true);
    wait("the library", || {
        Some(p.remote.tracks()).filter(|t| !t.is_empty())
    });
    lock(&p.remote.state).address.clear();
    p.remote.unpair(&p.host_id);
    wait("the host to drop this computer", || {
        p.host.devices().is_empty().then_some(())
    });
}

#[test]
fn only_the_paired_certificate_is_trusted() {
    let p = setup("pinned");
    p.remote.pair(&p.host_id);
    let request = p
        .requests
        .recv_timeout(Duration::from_secs(10))
        .expect("the host is asked");
    p.host.respond(&request.id, true);
    wait("the library", || {
        Some(p.remote.tracks()).filter(|t| !t.is_empty())
    });
    // Another computer answering at the same address has another certificate.
    let other = setup("impostor");
    let (ip, port) = (Ipv4Addr::LOCALHOST, other.host.port());
    {
        let mut state = lock(&p.remote.state);
        state.nearby.get_mut(&p.host_id).unwrap().addresses = vec![(ip, port)];
        state.address.insert(p.host_id.clone(), (ip, port));
    }
    assert!(
        p.remote.get(&p.host_id, "/library").is_err(),
        "a different certificate must be refused"
    );
}

#[test]
fn the_cache_name_never_leaves_the_cache_folder() {
    let remote = Remote::new(temp("names"), "me".into(), "Me".into(), || {});
    lock(&remote.state)
        .extensions
        .insert("r:abc:def".into(), "../../x".into());
    let path = remote.path_of("r:abc:def").unwrap();
    assert!(path.starts_with(remote.cache_dir()) && path.to_string_lossy().ends_with(".bin"));
    assert!(remote.path_of("/not/remote").is_none());
}

#[test]
fn info_says_which_pairing_this_computer_speaks() {
    // A device reads this before it starts a pairing, and tells the person to update an older computer app, which says nothing.
    let p = setup("info-protocol");
    let client = Client::new(None, Duration::from_secs(5)).expect("client");
    let info: serde_json::Value = client
        .agent
        .get(&format!("https://127.0.0.1:{}/info", p.host.port()))
        .call()
        .expect("info")
        .into_json()
        .expect("json");
    assert_eq!(info["pairing"], 2);
}

#[test]
fn the_first_pairing_protocol_is_refused_with_a_request_to_update() {
    // The first protocol let the device choose the nonce the code is made from, which does not stop someone in the middle,
    // so a device that still uses it is told to update instead of being paired.
    let p = setup("old-protocol");
    let client = Client::new(None, Duration::from_secs(5)).expect("client");
    let sent = client
        .agent
        .post(&format!("https://127.0.0.1:{}/pair", p.host.port()))
        .set("Content-Type", "application/json")
        .send_string(r#"{"id":"old-phone","name":"Old phone","nonce":"n"}"#);
    match sent {
        Err(ureq::Error::Status(426, _)) => {}
        other => panic!("expected 426 Upgrade Required, got {other:?}"),
    }
    assert!(
        p.requests.recv_timeout(Duration::from_millis(300)).is_err(),
        "nobody is asked about a pairing that is refused"
    );
}

#[test]
// The closure hands back ureq's own error, which newer Clippy calls large; it only matters to this test.
#[allow(clippy::result_large_err)]
fn a_pairing_cannot_finish_with_a_nonce_that_was_not_committed_to() {
    let p = setup("wrong-nonce");
    let client = Client::new(None, Duration::from_secs(5)).expect("client");
    let base = format!("https://127.0.0.1:{}", p.host.port());
    let post = |path: &str, body: String| {
        client
            .agent
            .post(&format!("{base}{path}"))
            .set("Content-Type", "application/json")
            .send_string(&body)
    };
    let committed = post(
        "/pair/start",
        json!({ "id": "phone", "name": "Phone", "commit": crate::share::nonce_commitment("the real nonce") }).to_string(),
    );
    assert!(committed.is_ok(), "start: {committed:?}");
    // Revealing some other nonce is refused, and nobody is asked.
    match post(
        "/pair/finish",
        json!({ "id": "phone", "nonce": "a different nonce" }).to_string(),
    ) {
        Err(ureq::Error::Status(403, _)) => {}
        other => panic!("expected 403, got {other:?}"),
    }
    assert!(p.requests.recv_timeout(Duration::from_millis(300)).is_err());
}

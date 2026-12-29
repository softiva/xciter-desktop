//! Shares this computer's library with paired Xciter devices on the local network.
//!
//! Devices find it by Bonjour. All traffic is TLS with this computer's own certificate. A new device
//! pins that certificate, and both sides show a code made from it, so the person pairing can tell
//! they are talking to the right computer. Afterwards every request carries a secret token.
//!
//! Pairing (protocol 2) is `POST /pair/start` then `POST /pair/finish`: the device first commits to a secret nonce, the computer answers
//! with its own, and only then does the device reveal its nonce. The code both people see is made from the certificate and both nonces,
//! so nobody in the middle can choose nonces that make the two codes agree (the device's is fixed before the computer's is known).
use crate::library::{Playlist, Track};
use crate::sync::lock;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use rand::RngCore;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const SERVICE: &str = "_xciter._tcp.local.";
const PREFERRED_PORT: u16 = 47921;
/// The pairing protocol this app speaks (`docs/pairing-protocol.md` in the phone apps' repository).
pub(crate) const PAIRING_PROTOCOL: u64 = 2;
/// What `/playlists` holds: 2 keeps the songs whose files cannot be found now. A device removes the songs that left a playlist only from 2 on.
const PLAYLISTS: u64 = 2;
/// How long a started pairing waits for the device to reveal its nonce.
const REVEAL_WINDOW: Duration = Duration::from_secs(30);
/// The least time between two pairing starts, so a guess at the code cannot be repeated quickly.
const MIN_GAP_BETWEEN_STARTS: Duration = Duration::from_secs(3);
/// How long the person at this computer has to answer.
const ANSWER_WINDOW: Duration = Duration::from_secs(90);

#[derive(Clone, Serialize, Deserialize)]
/// A device allowed to read this computer's music.
pub struct PairedDevice {
    /// The device's id.
    pub id: String,
    /// The device's name.
    pub name: String,
    token_hash: String,
}

#[derive(Serialize, Deserialize)]
struct Identity {
    host_id: String,
    cert: Vec<u8>,
    key: Vec<u8>,
    devices: Vec<PairedDevice>,
    #[serde(default = "yes")]
    enabled: bool,
}
fn yes() -> bool {
    true
}

#[derive(Clone, Serialize)]
/// Another device asking to pair, for the window to show.
pub struct PairRequest {
    /// The asking device's id.
    pub id: String,
    /// The asking device's name.
    pub name: String,
    /// The code the person compares with the one on the other device.
    pub code: String,
}

/// A pairing that has started: the device's commitment and the computer's nonce.
struct Pending {
    id: String,
    name: String,
    commit: String,
    host_nonce: String,
    started: Instant,
    /// True once the nonce was revealed and the person is being asked.
    asking: bool,
}

/// The one pairing that may be going on at a time, and when the last one started.
#[derive(Default)]
struct PairSlot {
    pending: Option<Pending>,
    last_start: Option<Instant>,
}

/// Why a pairing could not start or finish, and the HTTP answer for it.
#[derive(Debug, PartialEq)]
enum PairRefused {
    /// Another pairing is going on.
    Busy,
    /// A pairing started too soon after the last one.
    TooSoon,
    /// Nothing was started by this device, or it has run out of time.
    NotStarted,
    /// The revealed nonce is not the one committed to.
    BadNonce,
    /// The request is not what was expected.
    Malformed,
}

impl PairRefused {
    fn status(&self) -> &'static str {
        match self {
            PairRefused::Busy => "409 Conflict",
            PairRefused::TooSoon => "429 Too Many Requests",
            PairRefused::NotStarted => "404 Not Found",
            PairRefused::BadNonce => "403 Forbidden",
            PairRefused::Malformed => "400 Bad Request",
        }
    }
}

impl PairSlot {
    /// A device asks to pair with this commitment. Returns the computer's nonce for it.
    fn start(
        &mut self,
        now: Instant,
        id: &str,
        name: &str,
        commit: &str,
        host_nonce: String,
    ) -> Result<String, PairRefused> {
        let sound = commit.len() == 64 && commit.bytes().all(|b| b.is_ascii_hexdigit());
        if id.is_empty() || !sound {
            return Err(PairRefused::Malformed);
        }
        if let Some(pending) = &self.pending {
            if pending.asking || now.saturating_duration_since(pending.started) < REVEAL_WINDOW {
                return Err(PairRefused::Busy);
            }
            self.pending = None; // it was never revealed and has run out of time
        }
        if let Some(last) = self.last_start {
            if now.saturating_duration_since(last) < MIN_GAP_BETWEEN_STARTS {
                return Err(PairRefused::TooSoon);
            }
        }
        self.last_start = Some(now);
        self.pending = Some(Pending {
            id: id.to_string(),
            name: name.chars().take(60).collect(),
            commit: commit.to_lowercase(),
            host_nonce: host_nonce.clone(),
            started: now,
            asking: false,
        });
        Ok(host_nonce)
    }

    /// The device reveals its nonce. Returns the device's name and the computer's nonce, once, when the nonce is the one committed to.
    /// A wrong nonce ends the pairing, so there is no second guess.
    fn reveal(
        &mut self,
        now: Instant,
        id: &str,
        nonce: &str,
    ) -> Result<(String, String), PairRefused> {
        let Some(pending) = self.pending.as_mut() else {
            return Err(PairRefused::NotStarted);
        };
        if pending.id != id || pending.asking {
            return Err(PairRefused::NotStarted);
        }
        if now.saturating_duration_since(pending.started) >= REVEAL_WINDOW {
            self.pending = None;
            return Err(PairRefused::NotStarted);
        }
        if nonce_commitment(nonce) != pending.commit {
            self.pending = None;
            return Err(PairRefused::BadNonce);
        }
        pending.asking = true;
        Ok((pending.name.clone(), pending.host_nonce.clone()))
    }

    fn clear(&mut self) {
        self.pending = None;
    }
}

struct Shared {
    path: PathBuf,
    name: String,
    fingerprint: String,
    identity: Mutex<Identity>,
    songs: Mutex<HashMap<String, (Track, PathBuf)>>,
    /// The playlists as paired devices see them: their songs by the ids the songs are served under.
    playlists: Mutex<Vec<Playlist>>,
    waiting: Mutex<HashMap<String, Sender<bool>>>,
    pairing: Mutex<PairSlot>,
    on_request: Box<dyn Fn(PairRequest) + Send + Sync>,
    enabled: AtomicBool,
    allowed: AtomicBool,
    port: AtomicU16,
    library_version: AtomicU64,
    mdns: Mutex<Option<ServiceDaemon>>,
}

#[derive(Clone)]
/// This computer's music, served over TLS to paired devices and announced on the network.
pub struct Share {
    shared: Arc<Shared>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn sha(text: &[u8]) -> String {
    hex(&Sha256::digest(text))
}

/// What a device sends first: a commitment to its nonce, so that it cannot choose the nonce after seeing the computer's.
pub fn nonce_commitment(nonce: &str) -> String {
    sha(nonce.as_bytes())
}

/// The code both sides show. It is made from the certificate and both nonces. The device's nonce is committed to before the computer's
/// is known, so someone in the middle cannot pick nonces that make the two codes agree.
pub fn pairing_code(fingerprint: &str, device_nonce: &str, host_nonce: &str) -> String {
    let digest = Sha256::digest(
        format!("xciter-pairing-2:{fingerprint}:{device_nonce}:{host_nonce}").as_bytes(),
    );
    format!(
        "{:06}",
        u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000
    )
}

/// A fresh nonce for the computer's side of a pairing.
fn new_nonce() -> String {
    let mut random = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut random);
    hex(&random)
}

/// The saved identity, or a new one with a fresh certificate; `None` only if no certificate can be made.
fn load_identity(path: &Path) -> Option<Identity> {
    if let Some(found) = fs::read(path)
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
    {
        return Some(found);
    }
    let made = rcgen::generate_simple_self_signed(vec!["xciter.local".to_string()]).ok()?;
    let mut id = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut id);
    Some(Identity {
        host_id: hex(&id),
        cert: made.cert.der().to_vec(),
        key: made.key_pair.serialize_der(),
        devices: Vec::new(),
        enabled: true,
    })
}

impl Share {
    /// `allowed` is false while the license does not cover sharing (see `license::DESKTOP_NETWORK_NEEDS_PRO`): then nothing is advertised and nobody is answered.
    pub fn start(
        dir: PathBuf,
        name: String,
        allowed: bool,
        on_request: impl Fn(PairRequest) + Send + Sync + 'static,
    ) -> Option<Self> {
        let path = dir.join("share.json");
        let identity = load_identity(&path)?;
        let fingerprint = sha(&identity.cert);
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .ok()?
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(identity.cert.clone())],
                    PrivatePkcs8KeyDer::from(identity.key.clone()).into(),
                )
                .ok()?;
        let config = Arc::new(config);
        let listener = TcpListener::bind(("0.0.0.0", PREFERRED_PORT))
            .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))
            .ok()?;
        let port = listener.local_addr().ok()?.port();
        let enabled = identity.enabled;
        let shared = Arc::new(Shared {
            path,
            name,
            fingerprint,
            identity: Mutex::new(identity),
            songs: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            pairing: Mutex::new(PairSlot::default()),
            on_request: Box::new(on_request),
            enabled: AtomicBool::new(enabled),
            allowed: AtomicBool::new(allowed),
            port: AtomicU16::new(port),
            playlists: Mutex::new(Vec::new()),
            library_version: AtomicU64::new(0),
            mdns: Mutex::new(None),
        });
        let share = Self {
            shared: shared.clone(),
        };
        share.save();
        if enabled && allowed {
            share.advertise();
        }
        thread::Builder::new()
            .name("xciter-share".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if !shared.enabled.load(Ordering::Relaxed)
                        || !shared.allowed.load(Ordering::Relaxed)
                    {
                        continue;
                    }
                    let (shared, config) = (shared.clone(), config.clone());
                    thread::spawn(move || {
                        let _ = serve(stream, shared, config);
                    });
                }
            })
            .ok()?;
        Some(share)
    }

    fn save(&self) {
        let identity = lock(&self.shared.identity);
        if let Ok(data) = serde_json::to_vec(&*identity) {
            let _ = fs::write(&self.shared.path, data);
        }
    }

    fn advertise(&self) {
        // Unit tests are given the address, and are not announced: a dozen announcers starting on one computer answer each other with
        // thousands of multicast packets a second, and connections to 127.0.0.1 are lost while that lasts.
        if cfg!(test) {
            return;
        }
        let shared = &self.shared;
        if lock(&shared.mdns).is_some() {
            return;
        }
        let Ok(daemon) = ServiceDaemon::new() else {
            return;
        };
        let id = lock(&shared.identity).host_id.clone();
        let host = format!("xciter-{}.local.", &id[..8]);
        let properties = [("id", id.as_str()), ("v", "1")];
        if let Ok(info) = ServiceInfo::new(
            SERVICE,
            &shared.name,
            &host,
            "",
            shared.port.load(Ordering::Relaxed),
            &properties[..],
        ) {
            let _ = daemon.register(info.enable_addr_auto());
        }
        *lock(&shared.mdns) = Some(daemon);
    }

    /// Whether sharing is switched on.
    pub fn enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Relaxed)
    }

    /// Switches sharing on or off, and saves it.
    pub fn set_enabled(&self, on: bool) {
        self.shared.enabled.store(on, Ordering::Relaxed);
        lock(&self.shared.identity).enabled = on;
        self.save();
        self.apply();
    }

    /// Whether the license lets this computer be found and shared with; the person's own On/Off choice is kept either way.
    pub fn allowed(&self) -> bool {
        self.shared.allowed.load(Ordering::Relaxed)
    }

    /// Lets sharing run or not, as the license allows; while not allowed nothing is announced or answered.
    pub fn set_allowed(&self, on: bool) {
        self.shared.allowed.store(on, Ordering::Relaxed);
        self.apply();
    }

    /// Advertises on the network only while it is both switched on and allowed.
    fn apply(&self) {
        if self.enabled() && self.allowed() {
            self.advertise();
        } else if let Some(daemon) = lock(&self.shared.mdns).take() {
            let _ = daemon.shutdown();
        }
    }

    /// The name other devices see.
    pub fn name(&self) -> String {
        self.shared.name.clone()
    }
    /// This computer's own device id, which other devices know it by (and which it must not offer to itself).
    /// The port the sharing server listens on.
    pub fn port(&self) -> u16 {
        self.shared.port.load(Ordering::Relaxed)
    }
    /// This computer's id as other devices know it.
    pub fn host_id(&self) -> String {
        lock(&self.shared.identity).host_id.clone()
    }
    /// The devices allowed to read this computer's music.
    pub fn devices(&self) -> Vec<PairedDevice> {
        lock(&self.shared.identity).devices.clone()
    }

    /// Removes a device: its token stops working.
    pub fn forget(&self, id: &str) {
        lock(&self.shared.identity).devices.retain(|d| d.id != id);
        self.save();
    }

    /// The person's answer to a pairing request.
    pub fn respond(&self, id: &str, allow: bool) {
        if let Some(waiting) = lock(&self.shared.waiting).remove(id) {
            let _ = waiting.send(allow);
        }
    }

    /// Replaces the songs and playlists offered to paired devices, and tells them the library changed.
    /// A playlist keeps this computer's own songs even when their files cannot be found now, such as on an unplugged drive: an entry that is
    /// not in the library means that, and a song that is no entry was taken out. A song from a third device is left out.
    pub fn set_library(&self, songs: &[Track], playlists: &[Playlist]) {
        let map: HashMap<String, (Track, PathBuf)> = songs
            .iter()
            .map(|t| (served_id(&t.id), (t.clone(), PathBuf::from(&t.id))))
            .collect();
        let lists: Vec<Playlist> = playlists
            .iter()
            .map(|list| Playlist {
                id: list.id.clone(),
                name: list.name.clone(),
                songs: list
                    .songs
                    .iter()
                    .filter(|song| !crate::remote::is_remote(song))
                    .map(|song| served_id(song))
                    .collect(),
            })
            .collect();
        let digest = Sha256::digest(serde_json::to_vec(&(songs, &lists)).unwrap_or_default());
        let version = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
        *lock(&self.shared.songs) = map;
        *lock(&self.shared.playlists) = lists;
        self.shared
            .library_version
            .store(version, Ordering::Relaxed);
    }
}

/// The id a song is offered under: it says nothing about where the file is.
pub(crate) fn served_id(song: &str) -> String {
    sha(song.as_bytes())[..32].to_string()
}

type Tls = StreamOwned<ServerConnection, TcpStream>;

fn respond(tls: &mut Tls, status: &str, kind: &str, body: &[u8]) -> std::io::Result<()> {
    write!(tls, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    tls.write_all(body)?;
    tls.flush()
}

/// One request's first line and headers. The body, if any, is still on the stream.
struct Request {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
}

/// Reads up to the blank line after the headers; `None` if the stream ends first or the head is over 16 KiB.
fn read_request(tls: &mut Tls) -> std::io::Result<Option<Request>> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if tls.read(&mut byte)? == 0 || head.len() > 16 * 1024 {
            return Ok(None);
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head).to_string();
    let mut lines = text.split("\r\n");
    let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
    let (method, target) = (
        first.first().copied().unwrap_or(""),
        first.get(1).copied().unwrap_or(""),
    );
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            headers.insert(key.trim().to_lowercase(), value.trim().to_string());
        }
    }
    let mut parts = target.split('?');
    let (path, query) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    Ok(Some(Request {
        method: method.to_string(),
        path: path.to_string(),
        query: query.to_string(),
        headers,
    }))
}

/// Removes the paired device whose token the request carries, and only that one, and saves the list.
fn unpair(shared: &Shared, headers: &HashMap<String, String>) {
    let token = headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if token.is_empty() {
        return;
    }
    let hashed = sha(token.as_bytes());
    let mut identity = lock(&shared.identity);
    identity.devices.retain(|d| d.token_hash != hashed);
    if let Ok(data) = serde_json::to_vec(&*identity) {
        // If it cannot be saved the device is still gone until the app is closed.
        let _ = fs::write(&shared.path, data);
    }
}

/// Whether the request carries the token of a device paired with this computer.
fn is_paired(shared: &Shared, headers: &HashMap<String, String>) -> bool {
    let token = headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let hashed = sha(token.as_bytes());
    !token.is_empty()
        && lock(&shared.identity)
            .devices
            .iter()
            .any(|d| d.token_hash == hashed)
}

/// Answers one connection. `/info`, `/pair/start` and `/pair/finish` are open; everything else needs a paired device's token.
fn serve(tcp: TcpStream, shared: Arc<Shared>, config: Arc<ServerConfig>) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(120)))?;
    let connection = ServerConnection::new(config).map_err(std::io::Error::other)?;
    let mut tls = StreamOwned::new(connection, tcp);
    let Some(request) = read_request(&mut tls)? else {
        return Ok(());
    };
    let (method, path) = (request.method.as_str(), request.path.as_str());

    if method == "GET" && path == "/info" {
        return serve_info(&mut tls, &shared);
    }
    if method == "POST" && path == "/pair/start" {
        let body = read_body(&mut tls, &request)?;
        return pair_start(&mut tls, &shared, &body);
    }
    if method == "POST" && path == "/pair/finish" {
        let body = read_body(&mut tls, &request)?;
        return pair_finish(&mut tls, &shared, &body);
    }
    if method == "POST" && path == "/pair" {
        // The first protocol let the device choose the nonce the code is made from, which does not stop someone in the middle.
        // Its body is read first so the answer is not lost to a reset when the connection closes.
        let _ = read_body(&mut tls, &request)?;
        return respond(
            &mut tls,
            "426 Upgrade Required",
            "text/plain",
            b"update Xciter on the device to pair",
        );
    }
    if !is_paired(&shared, &request.headers) {
        return respond(&mut tls, "401 Unauthorized", "text/plain", b"not paired");
    }
    // A device that unpairs says so, with its own token, and is taken off this computer's list.
    if method == "POST" && path == "/unpair" {
        unpair(&shared, &request.headers);
        return respond(&mut tls, "200 OK", "text/plain", b"unpaired");
    }
    if method == "GET" && path == "/library" {
        return serve_library(&mut tls, &shared);
    }
    if method == "GET" && path == "/playlists" {
        return serve_playlists(&mut tls, &shared);
    }
    if method == "GET" {
        if let Some(id) = path.strip_prefix("/file/") {
            return serve_file(&mut tls, &shared, id);
        }
        if let Some(id) = path.strip_prefix("/art/") {
            return serve_art(&mut tls, &shared, id, &request.query);
        }
    }
    respond(&mut tls, "404 Not Found", "text/plain", b"not found")
}

fn serve_info(tls: &mut Tls, shared: &Shared) -> std::io::Result<()> {
    let id = lock(&shared.identity).host_id.clone();
    let library_version = shared.library_version.load(Ordering::Relaxed);
    // `pairing` tells a device which pairing this computer speaks before it starts one; older computer apps say nothing.
    let info = json!({ "id": id, "name": shared.name, "version": 1, "pairing": PAIRING_PROTOCOL, "playlists": PLAYLISTS, "libraryVersion": library_version });
    respond(
        tls,
        "200 OK",
        "application/json",
        info.to_string().as_bytes(),
    )
}

/// A song as paired devices read it. `genres`, `composers` and `year` are there only when the file says them; older devices pass over them.
fn song_json(id: &str, t: &Track) -> serde_json::Value {
    let mut song = json!({
        "id": id, "title": t.title, "artist": t.artist, "album": t.album, "albumArtist": t.album_artist,
        "trackNumber": t.track_number, "discNumber": t.disc_number, "duration": t.duration, "kind": t.kind, "sampleRate": t.sample_rate, "size": t.size,
        "ext": Path::new(&t.id).extension().and_then(|e| e.to_str()).unwrap_or(""),
        "gain": { "trackGain": t.gain.track_gain, "albumGain": t.gain.album_gain, "trackPeak": t.gain.track_peak, "albumPeak": t.gain.album_peak },
    });
    if let (Some(song), Ok(serde_json::Value::Object(details))) =
        (song.as_object_mut(), serde_json::to_value(&t.details))
    {
        song.extend(details);
    }
    song
}

fn serve_library(tls: &mut Tls, shared: &Shared) -> std::io::Result<()> {
    let songs: Vec<_> = lock(&shared.songs)
        .iter()
        .map(|(id, (t, _))| song_json(id, t))
        .collect();
    respond(
        tls,
        "200 OK",
        "application/json",
        serde_json::to_vec(&songs)?.as_slice(),
    )
}

fn serve_playlists(tls: &mut Tls, shared: &Shared) -> std::io::Result<()> {
    let body = serde_json::to_vec(&*lock(&shared.playlists))?;
    respond(tls, "200 OK", "application/json", &body)
}

fn serve_file(tls: &mut Tls, shared: &Shared, id: &str) -> std::io::Result<()> {
    let found = lock(&shared.songs).get(id).map(|(_, p)| p.clone());
    let Some(file) = found else {
        return respond(tls, "404 Not Found", "text/plain", b"no such song");
    };
    // Said in so many words: without an answer the device could not tell this from a lost connection.
    let (mut opened, length) =
        match File::open(file).and_then(|f| f.metadata().map(|m| (f, m.len()))) {
            Ok(found) => found,
            Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => {
                return respond(tls, "404 Not Found", "text/plain", b"the file is gone")
            }
            Err(_) => {
                return respond(
                    tls,
                    "500 Internal Server Error",
                    "text/plain",
                    b"the file cannot be read",
                )
            }
        };
    write!(tls, "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n")?;
    std::io::copy(&mut opened, tls)?;
    tls.flush()
}

fn serve_art(tls: &mut Tls, shared: &Shared, id: &str, query: &str) -> std::io::Result<()> {
    let found = lock(&shared.songs).get(id).map(|(_, p)| p.clone());
    let size: u32 = query
        .strip_prefix("size=")
        .and_then(|v| v.parse().ok())
        .unwrap_or(256)
        .clamp(32, 1024);
    let data = found.and_then(|p| crate::library::artwork_bytes(&p.to_string_lossy(), size));
    match data {
        Some(data) => respond(tls, "200 OK", "image/jpeg", &data),
        None => respond(tls, "404 Not Found", "text/plain", b"no art"),
    }
}

/// The request body, at most 4 KiB.
fn read_body(tls: &mut Tls, request: &Request) -> std::io::Result<Vec<u8>> {
    let length: usize = request
        .headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .min(4096);
    let mut body = vec![0u8; length];
    tls.read_exact(&mut body)?;
    Ok(body)
}

fn refuse(tls: &mut Tls, why: PairRefused) -> std::io::Result<()> {
    respond(tls, why.status(), "text/plain", b"not now")
}

/// Step one: the device commits to its nonce and gets the computer's.
fn pair_start(tls: &mut Tls, shared: &Arc<Shared>, body: &[u8]) -> std::io::Result<()> {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let (Some(id), Some(name), Some(commit)) = (
        value["id"].as_str(),
        value["name"].as_str(),
        value["commit"].as_str(),
    ) else {
        return refuse(tls, PairRefused::Malformed);
    };
    let answer = lock(&shared.pairing).start(Instant::now(), id, name, commit, new_nonce());
    match answer {
        Ok(nonce) => respond(
            tls,
            "200 OK",
            "application/json",
            json!({ "nonce": nonce }).to_string().as_bytes(),
        ),
        Err(why) => refuse(tls, why),
    }
}

/// Ends a pairing's place in the slot however the request leaves.
struct SlotGuard<'a>(&'a Shared);
impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.pairing).clear();
    }
}

/// Step two: the device reveals its nonce; the person at this computer is asked, and the device gets its token if they allow it.
fn pair_finish(tls: &mut Tls, shared: &Arc<Shared>, body: &[u8]) -> std::io::Result<()> {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let (Some(id), Some(nonce)) = (value["id"].as_str(), value["nonce"].as_str()) else {
        return refuse(tls, PairRefused::Malformed);
    };
    let revealed = lock(&shared.pairing).reveal(Instant::now(), id, nonce);
    let (name, host_nonce) = match revealed {
        Ok(found) => found,
        Err(why) => return refuse(tls, why),
    };
    let _in_the_slot = SlotGuard(shared);
    let (answer, waiting) = channel();
    lock(&shared.waiting).insert(id.to_string(), answer);
    (shared.on_request)(PairRequest {
        id: id.to_string(),
        name: name.clone(),
        code: pairing_code(&shared.fingerprint, nonce, &host_nonce),
    });
    let allowed = waiting.recv_timeout(ANSWER_WINDOW).unwrap_or(false);
    lock(&shared.waiting).remove(id);
    if !allowed {
        return respond(tls, "403 Forbidden", "text/plain", b"declined");
    }
    let mut secret = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut secret);
    let token = hex(&secret);
    {
        let mut identity = lock(&shared.identity);
        identity.devices.retain(|d| d.id != id);
        identity.devices.push(PairedDevice {
            id: id.to_string(),
            name,
            token_hash: sha(token.as_bytes()),
        });
        let data = serde_json::to_vec(&*identity)?;
        fs::write(&shared.path, data)?;
    }
    let host_id = lock(&shared.identity).host_id.clone();
    respond(
        tls,
        "200 OK",
        "application/json",
        json!({ "token": token, "hostId": host_id, "name": shared.name })
            .to_string()
            .as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xciter-share-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn shared_with(devices: Vec<PairedDevice>) -> Shared {
        let mut identity = load_identity(&temp("unused").join("share.json")).unwrap();
        identity.devices = devices;
        Shared {
            path: PathBuf::new(),
            name: "Test".into(),
            fingerprint: String::new(),
            identity: Mutex::new(identity),
            songs: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            pairing: Mutex::new(PairSlot::default()),
            on_request: Box::new(|_| {}),
            enabled: AtomicBool::new(true),
            allowed: AtomicBool::new(true),
            port: AtomicU16::new(0),
            playlists: Mutex::new(Vec::new()),
            library_version: AtomicU64::new(0),
            mdns: Mutex::new(None),
        }
    }

    fn bearer(token: &str) -> HashMap<String, String> {
        HashMap::from([("authorization".to_string(), format!("Bearer {token}"))])
    }

    fn paired(id: &str, token: &str) -> PairedDevice {
        PairedDevice {
            id: id.into(),
            name: id.into(),
            token_hash: sha(token.as_bytes()),
        }
    }

    #[test]
    fn unpairing_takes_off_only_the_device_whose_token_asked() {
        let shared = shared_with(vec![paired("phone", "one"), paired("tablet", "two")]);
        unpair(&shared, &bearer("one"));
        assert!(!is_paired(&shared, &bearer("one")));
        assert!(is_paired(&shared, &bearer("two")));
    }

    #[test]
    fn unpairing_with_no_token_or_an_unknown_one_changes_nothing() {
        let shared = shared_with(vec![paired("phone", "one")]);
        unpair(&shared, &HashMap::new());
        unpair(&shared, &bearer("someone-else"));
        assert!(is_paired(&shared, &bearer("one")));
    }

    #[test]
    fn the_pairing_code_is_six_digits_and_the_same_on_both_devices() {
        let code = pairing_code("fingerprint", "device", "host");
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(code, pairing_code("fingerprint", "device", "host"));
        assert_ne!(code, pairing_code("fingerprint", "other", "host"));
        assert_ne!(code, pairing_code("fingerprint", "device", "other"));
        assert_ne!(code, pairing_code("another certificate", "device", "host"));
    }

    /// The same inputs must give the same code in every app that pairs (desktop, Android, iPhone): these are the shared test vectors.
    #[test]
    fn the_pairing_code_and_commitment_match_the_other_apps() {
        let (fingerprint, device, host) = (
            "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
            "0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210",
        );
        assert_eq!(
            nonce_commitment(device),
            "3eb1bd439947eb762998e566ccc2e099c791118b2f40579cc4f7da2b5061b7f9"
        );
        assert_eq!(pairing_code(fingerprint, device, host), "411484");
    }

    fn commit_to(nonce: &str) -> String {
        nonce_commitment(nonce)
    }

    #[test]
    fn a_pairing_needs_the_nonce_that_was_committed_to() {
        let mut slot = PairSlot::default();
        let t0 = Instant::now();
        let host_nonce = slot
            .start(
                t0,
                "phone",
                "Phone",
                &commit_to("secret"),
                "host-nonce".into(),
            )
            .unwrap();
        assert_eq!(host_nonce, "host-nonce");
        let (name, answered) = slot
            .reveal(t0 + Duration::from_secs(1), "phone", "secret")
            .unwrap();
        assert_eq!((name.as_str(), answered.as_str()), ("Phone", "host-nonce"));
    }

    #[test]
    fn a_different_nonce_ends_the_pairing_with_no_second_guess() {
        let mut slot = PairSlot::default();
        let t0 = Instant::now();
        slot.start(t0, "phone", "Phone", &commit_to("secret"), "h".into())
            .unwrap();
        assert_eq!(
            slot.reveal(t0, "phone", "another"),
            Err(PairRefused::BadNonce)
        );
        assert_eq!(
            slot.reveal(t0, "phone", "secret"),
            Err(PairRefused::NotStarted),
            "the right nonce no longer works once a wrong one was sent"
        );
    }

    #[test]
    fn only_one_pairing_at_a_time_and_a_pause_between_starts() {
        let mut slot = PairSlot::default();
        let t0 = Instant::now();
        slot.start(t0, "one", "One", &commit_to("a"), "h1".into())
            .unwrap();
        assert_eq!(
            slot.start(
                t0 + Duration::from_secs(5),
                "two",
                "Two",
                &commit_to("b"),
                "h2".into()
            ),
            Err(PairRefused::Busy),
            "a started pairing holds the place"
        );
        // After it runs out unrevealed, another may start, but not within the pause after the last start.
        let late = t0 + REVEAL_WINDOW + Duration::from_secs(1);
        assert!(slot
            .start(late, "two", "Two", &commit_to("b"), "h2".into())
            .is_ok());
        let mut quick = PairSlot::default();
        quick
            .start(t0, "one", "One", &commit_to("a"), "h1".into())
            .unwrap();
        quick.reveal(t0, "one", "wrong").unwrap_err();
        assert_eq!(
            quick.start(
                t0 + Duration::from_secs(1),
                "one",
                "One",
                &commit_to("a"),
                "h3".into()
            ),
            Err(PairRefused::TooSoon)
        );
        assert!(quick
            .start(
                t0 + MIN_GAP_BETWEEN_STARTS,
                "one",
                "One",
                &commit_to("a"),
                "h3".into()
            )
            .is_ok());
    }

    #[test]
    fn a_revealed_pairing_holds_the_place_until_it_is_cleared() {
        let mut slot = PairSlot::default();
        let t0 = Instant::now();
        slot.start(t0, "phone", "Phone", &commit_to("s"), "h".into())
            .unwrap();
        slot.reveal(t0, "phone", "s").unwrap();
        let much_later = t0 + Duration::from_secs(80);
        assert_eq!(
            slot.start(much_later, "other", "Other", &commit_to("x"), "h2".into()),
            Err(PairRefused::Busy),
            "while the person is being asked nobody else can start"
        );
        assert_eq!(
            slot.reveal(much_later, "phone", "s"),
            Err(PairRefused::NotStarted),
            "a nonce is revealed once"
        );
        slot.clear();
        assert!(slot
            .start(
                much_later + MIN_GAP_BETWEEN_STARTS,
                "other",
                "Other",
                &commit_to("x"),
                "h2".into()
            )
            .is_ok());
    }

    #[test]
    fn a_pairing_that_is_never_revealed_runs_out_of_time() {
        let mut slot = PairSlot::default();
        let t0 = Instant::now();
        slot.start(t0, "phone", "Phone", &commit_to("s"), "h".into())
            .unwrap();
        assert_eq!(
            slot.reveal(t0 + REVEAL_WINDOW, "phone", "s"),
            Err(PairRefused::NotStarted)
        );
    }

    #[test]
    fn only_the_device_that_started_can_reveal() {
        let mut slot = PairSlot::default();
        let t0 = Instant::now();
        slot.start(t0, "phone", "Phone", &commit_to("s"), "h".into())
            .unwrap();
        assert_eq!(
            slot.reveal(t0, "someone else", "s"),
            Err(PairRefused::NotStarted)
        );
        assert!(
            slot.reveal(t0, "phone", "s").is_ok(),
            "the real device is not locked out by that"
        );
    }

    #[test]
    fn a_malformed_start_is_refused() {
        let mut slot = PairSlot::default();
        let t0 = Instant::now();
        assert_eq!(
            slot.start(t0, "", "Phone", &commit_to("s"), "h".into()),
            Err(PairRefused::Malformed)
        );
        assert_eq!(
            slot.start(t0, "phone", "Phone", "short", "h".into()),
            Err(PairRefused::Malformed)
        );
        assert_eq!(
            slot.start(t0, "phone", "Phone", &"z".repeat(64), "h".into()),
            Err(PairRefused::Malformed)
        );
    }

    #[test]
    fn a_saved_identity_is_read_back_unchanged() {
        let path = temp("identity").join("share.json");
        let made = load_identity(&path).unwrap();
        fs::write(&path, serde_json::to_vec(&made).unwrap()).unwrap();
        let read = load_identity(&path).unwrap();
        assert_eq!(read.host_id, made.host_id);
        assert_eq!(read.cert, made.cert);
        assert!(read.enabled);
    }

    #[test]
    fn an_unreadable_identity_file_is_replaced_by_a_new_identity() {
        let path = temp("corrupt").join("share.json");
        fs::write(&path, b"not json").unwrap();
        let made = load_identity(&path).unwrap();
        assert_eq!(made.host_id.len(), 16);
        assert!(!made.cert.is_empty());
        assert!(made.devices.is_empty());
    }

    #[test]
    fn only_a_paired_device_token_is_accepted() {
        let shared = shared_with(vec![PairedDevice {
            id: "phone".into(),
            name: "Phone".into(),
            token_hash: sha(b"secret-token"),
        }]);
        assert!(is_paired(&shared, &bearer("secret-token")));
        assert!(!is_paired(&shared, &bearer("wrong-token")));
        assert!(!is_paired(&shared, &bearer("")));
        assert!(!is_paired(&shared, &HashMap::new()));
    }

    #[test]
    fn a_song_is_sent_with_its_details_only_when_it_has_some() {
        let file = crate::library::tests::tone_file("sent.wav");
        let mut song = crate::library::track_from_file(&file).expect("a song");
        let plain = song_json("1", &song);
        for name in ["genres", "composers", "year"] {
            assert!(plain.get(name).is_none(), "{name} is left out");
        }
        song.details = crate::song_details::SongDetails {
            genres: vec!["Jazz".into(), "Blues".into()],
            composers: vec!["Bach, J.S.".into()],
            year: 1964,
        };
        let mut sent = song_json("1", &song);
        assert_eq!(sent["genres"], json!(["Jazz", "Blues"]));
        assert_eq!(sent["composers"], json!(["Bach, J.S."]));
        assert_eq!(sent["year"], json!(1964));
        let names = sent.as_object_mut().expect("a song");
        names.retain(|name, _| !["genres", "composers", "year"].contains(&name.as_str()));
        assert_eq!(sent, plain, "nothing else is different");
    }

    #[test]
    fn a_hashed_empty_token_never_matches() {
        // Even if a device were stored with the hash of the empty token, no token is no access.
        let shared = shared_with(vec![PairedDevice {
            id: "odd".into(),
            name: "Odd".into(),
            token_hash: sha(b""),
        }]);
        assert!(!is_paired(&shared, &bearer("")));
    }
}
